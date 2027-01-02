//! Input and pagination contracts that are not covered by still images.
use super::*;
use std::{sync::Arc, time::Duration};

mod parity;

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
    let (canvas, _bitmap) = Canvas::offscreen(1100, 880, 1., &[]).unwrap();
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
fn deferred_steam_is_status_only_and_play_requests_connection() {
    on_surface(|canvas| {
        let (tx, rx) = channel();
        let mut next = model();
        next.steam_deferred = true;
        next.can_play = false;
        next.steam_name = None;
        let mut ui = Ui::new(next.clone(), tx);
        draw(&mut ui, canvas, 806.);
        assert_eq!(ui.play_caption(), "Включите Steam");
        assert!(!hit(&ui, |k| *k == Key::Play).enabled);
        next.can_play = true;
        next.steam_preview = Some("LocalUser".into());
        ui.update(next);
        draw(&mut ui, canvas, 806.);
        assert_eq!(ui.play_caption(), "Играть");
        let status = ui
            .accessible_items()
            .into_iter()
            .find(|item| item.name == "Steam: LocalUser")
            .unwrap();
        assert!(!status.enabled && !status.invokes());
        click(&mut ui, status.area);
        ui.accessible_action(&status, true);
        assert!(rx.try_recv().is_err());
        let play = hit(&ui, |key| *key == Key::Play);
        assert!(play.enabled);
        let area = play.area;
        click(&mut ui, area);
        assert!(matches!(rx.try_recv(), Ok(Action::Play { .. })));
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

#[test]
fn network_route_selects_stable_adapter_and_requires_explicit_install() {
    use NetworkKey::*;
    on_surface(|canvas| {
        let (tx, rx) = channel();
        let mut m = model();
        m.network.routes.push(Choice {
            id: "guid-a".into(),
            label: "Radmin VPN".into(),
        });
        let mut ui = Ui::new(m.clone(), tx);
        ui.motion = false;
        let redraw = |ui: &mut Ui| {
            ui.tick();
            ui.draw(canvas, 804., 521.);
            canvas.end().unwrap();
        };
        let press = |ui: &mut Ui, key| {
            redraw(ui);
            let area = hit(ui, |k| *k == key).area;
            click(ui, area);
        };
        press(&mut ui, Key::Network(Open));
        assert!(matches!(rx.try_recv(), Ok(Action::RefreshNetwork)));
        redraw(&mut ui);
        assert!(ui.hit.iter().any(|h| h.id == Key::Play));
        assert!(ui.hit.iter().any(|h| h.id == Key::Network(Open)));
        assert!(ui.model.network.allow_steam);
        assert!(ui.model.network.auto_files);
        press(&mut ui, Key::Network(AutoFiles));
        assert!(matches!(rx.try_recv(), Ok(Action::AutoFiles(false))));
        assert_eq!(ui.route_name(), "Steam");
        press(&mut ui, Key::Combo(ROUTE));
        assert_eq!(ui.popup, Some(ROUTE));
        ui.key(40, false, false, false);
        assert!(
            matches!(rx.try_recv(),Ok(Action::SelectNetwork{id,allow_steam:true}) if id=="guid-a")
        );
        m.network.selected = "guid-a".into();
        ui.update(m.clone());
        assert_eq!(ui.route_name(), "Radmin VPN");
        press(&mut ui, Key::Network(ToggleSteam));
        assert!(
            matches!(rx.try_recv(),Ok(Action::SelectNetwork{id,allow_steam:false}) if id=="guid-a")
        );
        press(&mut ui, Key::Network(Check));
        assert!(matches!(rx.try_recv(), Ok(Action::CheckNetwork)));
        press(&mut ui, Key::Combo(ROUTE));
        m.network.routes.clear();
        ui.update(m.clone());
        ui.activate(Key::Choice(ROUTE, "guid-a".into()));
        assert!(rx.try_recv().is_err());
        assert_eq!(ui.route_name(), "Сеть недоступна");
        ui.key(27, false, false, false);
        press(&mut ui, Key::Network(Setup));
        assert!(canvas.metrics(ui.network_help(), Font::Paragraph, 552.).1 <= 120.);
        press(&mut ui, Key::Network(Generate));
        assert!(ui.network.name.starts_with("MC-"));
        press(&mut ui, Key::Network(CopyPassword));
        let mut copied = String::new();
        ui.copy_network_value(|s| {
            copied = s.into();
            true
        });
        assert_eq!(copied.len(), 20);
        assert!(
            ui.accessible_items()
                .iter()
                .all(|v| !v.name.contains(&copied) && !v.hint.contains(&copied))
        );
        press(&mut ui, Key::Network(Installer(Vpn::Radmin)));
        ui.key(27, false, false, false);
        assert!(rx.try_recv().is_err());
        press(&mut ui, Key::Network(Installer(Vpn::Hamachi)));
        ui.activate(Key::Network(Confirm(Vpn::Radmin)));
        assert!(rx.try_recv().is_err());
        press(&mut ui, Key::Network(Confirm(Vpn::Hamachi)));
        assert!(matches!(
            rx.try_recv(),
            Ok(Action::InstallVpn(Vpn::Hamachi))
        ));
        ui.key(27, false, false, false);
        assert!(!ui.network.visible() && ui.network.name.is_empty());
    });
}

#[test]
fn network_panel_keeps_steam_and_busy_state_at_all_scales() {
    use NetworkKey::*;
    on_surface(|_| {
        for dpi in [1., 1.25, 1.5, 2.] {
            let (canvas, _bitmap) =
                Canvas::offscreen((820. * dpi) as u32, (560. * dpi) as u32, dpi, &[]).unwrap();
            let mut m = model();
            m.running = true;
            m.network.selected = "vpn".into();
            m.network.routes.push(Choice {
                id: "vpn".into(),
                label: "Виртуальная сеть".into(),
            });
            let (tx, rx) = channel();
            let mut ui = Ui::new(m, tx);
            ui.motion = false;
            ui.activate(Key::Network(Open));
            ui.tick();
            assert!(matches!(rx.try_recv(), Ok(Action::RefreshNetwork)));
            ui.draw(&canvas, 820., 560.);
            canvas.end().unwrap();
            assert!(!hit(&ui, |k| *k == Key::Combo(ROUTE)).enabled);
            assert!(!hit(&ui, |k| *k == Key::Network(ToggleSteam)).enabled);
            assert!(hit(&ui, |k| *k == Key::Network(Check)).enabled);
            ui.activate(Key::Network(Setup));
            assert!(canvas.metrics(ui.network_help(), Font::Paragraph, 552.).1 <= 120.);
            ui.draw(&canvas, 820., 560.);
            canvas.end().unwrap();
            assert!(!hit(&ui, |k| *k == Key::Network(Installer(Vpn::Hamachi))).enabled);
            assert!(rx.try_recv().is_err());
        }
    });
}

#[test]
fn network_list_owns_scroll_and_recovers_focus_after_refresh() {
    use NetworkKey::*;
    let capture = std::env::var_os("LANMINECRAFT_UI_NETWORK").map(|_| qa_dir("network"));
    on_surface(|_| {
        let mut m = model();
        if capture.is_some() {
            m.background = reference_background();
            m.release = 569;
            m.changelog = history(569);
            m.steam_name = Some("MarkZamore".into());
            m.recommended_gb = Some(10);
        }
        m.network = Network {
            selected: "1".into(),
            status: "Radmin VPN · 26.1.2.3\nSteam подключён. Вход через Steam разрешён.".into(),
            routes: (1..=24)
                .map(|n| Choice {
                    id: n.to_string(),
                    label: match n {
                        1 => "Radmin VPN".into(),
                        2 => "Hamachi".into(),
                        3 => "Wi-Fi".into(),
                        _ => format!("Ethernet {n}"),
                    },
                })
                .collect(),
            ..Default::default()
        };
        for dpi in [1f32, 1.25, 1.5, 2.] {
            let (w, h) = (804., 521.);
            let (pw, ph) = ((w * dpi).ceil() as u32, (h * dpi).ceil() as u32);
            let (canvas, bitmap) = Canvas::offscreen(pw, ph, dpi, m.background).unwrap();
            let draw = |ui: &mut Ui, scene: &str| {
                ui.tick();
                ui.draw(&canvas, w, h);
                canvas.end().unwrap();
                if let Some(output) = &capture {
                    dump_png(&bitmap, pw, ph, output, &format!("{scene}-{dpi}"));
                }
            };
            let (tx, rx) = channel();
            let mut ui = Ui::new(m.clone(), tx);
            ui.motion = false;
            draw(&mut ui, "launcher");
            let network = hit(&ui, |k| *k == Key::Network(Open));
            assert_eq!(ui.scroll[0].max, 0.);
            for section in 0..3 {
                let transfer = hit(&ui, |k| *k == Key::Section(section));
                assert_eq!(transfer.area.h, network.area.h);
                assert_eq!(transfer.area.x, network.area.x);
                assert_eq!(transfer.area.w, network.area.w);
            }
            click(&mut ui, network.area);
            assert!(matches!(rx.try_recv(), Ok(Action::RefreshNetwork)));
            draw(&mut ui, "settings");
            ui.activate(Key::Combo(ROUTE));
            let (anchor, height) = ui.dropdown_anchor().unwrap();
            let origin = rect(anchor.x, anchor.bottom(), anchor.w, height);
            ui.dropdown(&canvas, origin);
            canvas.end().unwrap();
            let cursor = (origin.x + 24., origin.y + 60.);
            ui.pointer(cursor.0, cursor.1);
            ui.wheel(cursor.0, cursor.1, -3.);
            assert!(ui.scroll[4].offset > 0.);
            assert_eq!(ui.scroll[0].offset, 0.);
            ui.key(27, false, false, false);
            assert_eq!(ui.focus, Key::Combo(ROUTE));
            ui.activate(Key::Network(ToggleSteam));
            assert!(matches!(
                rx.try_recv(),
                Ok(Action::SelectNetwork {
                    allow_steam: false,
                    ..
                })
            ));
            let mut changed = m.clone();
            changed.network.allow_steam = false;
            changed.network.busy = true;
            changed.network.status = "Проверяем сетевые подключения…".into();
            ui.update(changed.clone());
            draw(&mut ui, "busy");
            assert!(!hit(&ui, |k| *k == Key::Network(ToggleSteam)).enabled);
            changed.network.busy = false;
            changed.network.status = "Radmin VPN · 26.1.2.3".into();
            ui.update(changed);
            draw(&mut ui, "local");
            let toggle = hit(&ui, |k| *k == Key::Network(ToggleSteam));
            click(&mut ui, toggle.area);
            assert!(matches!(
                rx.try_recv(),
                Ok(Action::SelectNetwork {
                    allow_steam: true,
                    ..
                })
            ));
            ui.activate(Key::Network(Setup));
            draw(&mut ui, "setup");
            ui.activate(Key::Network(Generate));
            draw(&mut ui, "generated");
            ui.activate(Key::Network(Installer(Vpn::Radmin)));
            draw(&mut ui, "radmin");
            ui.key(27, false, false, false);
            ui.activate(Key::Network(Installer(Vpn::Hamachi)));
            draw(&mut ui, "hamachi");
            assert!(rx.try_recv().is_err());
        }
    });
}

#[test]
fn network_requests_require_a_selected_friend_and_fresh_consent() {
    use NetworkKey::*;
    let capture = std::env::var_os("LANMINECRAFT_UI_NETWORK").map(|_| qa_dir("diagnostics"));
    on_surface(|_| {
        let mut m = model();
        m.release = 569;
        if capture.is_some() {
            m.background = reference_background();
            m.changelog = history(569);
        }
        m.running = true;
        m.steam_name = Some("Player".into());
        m.network.selected = "vpn".into();
        m.network.routes.push(Choice {
            id: "vpn".into(),
            label: "Radmin VPN".into(),
        });
        m.network.friends = vec![
            Choice {
                id: "1001".into(),
                label: "Игрок".into(),
            },
            Choice {
                id: "1002".into(),
                label: "Игрок".into(),
            },
        ];
        m.network.diagnostics = (1..6)
            .map(|i|format!("Игрок {i} · Гость · Radmin VPN\nПриём 1,25 · Отправка 0,60 Мбит/с\nПодтверждение 32 мс · 0 Б в очереди"))
            .collect();
        m.network.probe_status = "Проверка доступности и скорости по запросу.".into();
        for scale in [1f32, 1.25, 1.5, 2.] {
            let (w, h) = (804., 521.);
            let (pw, ph) = ((scale * w).ceil() as u32, (scale * h).ceil() as u32);
            let (canvas, bitmap) = Canvas::offscreen(pw, ph, scale, m.background).unwrap();
            let draw = |ui: &mut Ui, name: &str| {
                ui.tick();
                ui.draw(&canvas, w, h);
                canvas.end().unwrap();
                if let Some(output) = &capture {
                    dump_png(&bitmap, pw, ph, output, &format!("{name}-{scale}"));
                }
            };
            let (tx, rx) = channel();
            let mut ui = Ui::new(m.clone(), tx);
            ui.motion = false;
            ui.activate(Key::Network(Open));
            ui.activate(Key::Network(Diagnostics));
            assert!(matches!(rx.try_recv(), Ok(Action::RefreshNetwork)));
            assert!(matches!(rx.try_recv(), Ok(Action::WatchNetwork(true))));
            draw(&mut ui, "peers");
            assert!(!hit(&ui, |k| *k == Key::Network(Review)).enabled);
            assert!(ui.selected[FRIEND].is_empty());
            let clip = ui.scroll[NETWORK_SCROLL].clip;
            let main_offset = ui.scroll[0].offset;
            ui.wheel(clip.x + 16., clip.y + 16., -3.);
            let offset = ui.scroll[NETWORK_SCROLL].offset;
            assert!(offset > 0.);
            assert_eq!(ui.scroll[0].offset, main_offset);
            ui.wheel(clip.x, clip.bottom() + 24., -1.);
            assert!(ui.scroll[0].offset > main_offset);
            assert_eq!(ui.scroll[NETWORK_SCROLL].offset, offset);
            ui.wheel(clip.x, clip.bottom() + 24., 1.);
            ui.update(m.clone());
            assert_eq!(offset, ui.scroll[NETWORK_SCROLL].offset);
            let select = |ui: &mut Ui| {
                ui.activate(Key::Combo(FRIEND));
                ui.activate(Key::Choice(FRIEND, "1002".into()));
                ui.activate(Key::Network(Review));
            };
            select(&mut ui);
            draw(&mut ui, "review");
            assert!(ui.network_detail().contains("1002"));
            assert!(rx.try_recv().is_err());
            let stale = ui
                .accessible_items()
                .into_iter()
                .find(|k| k.name == "Отправить запрос")
                .unwrap();
            let mut changed = m.clone();
            changed.network.friends.pop();
            ui.update(changed);
            ui.activate(Key::Network(Send));
            assert!(rx.try_recv().is_err());
            ui.update(m.clone());
            select(&mut ui);
            draw(&mut ui, "reconnected");
            ui.accessible_action(&stale, true);
            assert!(rx.try_recv().is_err());
            ui.activate(Key::Network(Send));
            assert!(matches!(rx.try_recv(),Ok(Action::ProbeNetwork{peer}) if peer=="1002"));
            ui.key(27, false, false, false);
            assert!(matches!(rx.try_recv(), Ok(Action::WatchNetwork(false))));
            let mut steam = m.clone();
            steam.network.selected.clear();
            ui.update(steam);
            ui.activate(Key::Network(Diagnostics));
            draw(&mut ui, "steam");
            assert!(!hit(&ui, |k| *k == Key::Combo(FRIEND)).enabled);
            assert!(matches!(rx.try_recv(), Ok(Action::WatchNetwork(true))));
            ui.key(27, false, false, false);
            assert!(matches!(rx.try_recv(), Ok(Action::WatchNetwork(false))));
            ui.update(m.clone());
            ui.activate(Key::Network(Setup));
            ui.activate(Key::Network(Guides));
            draw(&mut ui, "guides");
            let clip = ui.scroll[NETWORK_SCROLL].clip;
            ui.wheel(clip.x + 16., clip.y + 16., -30.);
            assert!(ui.scroll[NETWORK_SCROLL].offset > 0.);
            draw(&mut ui, "guides-bottom");
            ui.key(27, false, false, false);
            ui.activate(Key::Network(Generate));
            ui.activate(Key::Network(Share));
            draw(&mut ui, "friends");
            select(&mut ui);
            draw(&mut ui, "share");
            assert!(rx.try_recv().is_err());
            ui.activate(Key::Network(Send));
            let action = rx.try_recv().unwrap();
            let Action::ShareNetwork { peer, credentials } = &action else {
                panic!("missing share")
            };
            assert_eq!(peer, "1002");
            assert!(
                !credentials.password.is_empty()
                    && !format!("{action:?}").contains(&credentials.password)
            );
            let mut accepted = m.clone();
            accepted.network.received = Some(NetworkInvite {
                sender: "Друг".into(),
                name: credentials.name.clone(),
                password: credentials.password.clone(),
                sequence: 6,
            });
            assert!(!format!("{accepted:?}").contains(&credentials.password));
            ui.update(accepted);
            draw(&mut ui, "invite");
            assert!(
                ui.accessible_items()
                    .iter()
                    .all(|i| !i.name.contains(&credentials.password))
            );
            ui.activate(Key::Network(CopyPassword));
            let mut copied = false;
            ui.copy_network_value(|value| {
                copied = value == credentials.password;
                true
            });
            assert!(copied);
            ui.key(27, false, false, false);
            assert!(matches!(rx.try_recv(), Ok(Action::DismissInvite(6))));
            assert!(rx.try_recv().is_err());
        }
    });
}

#[test]
fn network_expansion_keeps_main_and_transfers_active() {
    use NetworkKey::*;
    let capture = std::env::var_os("LANMINECRAFT_UI_NETWORK").map(|_| qa_dir("inline"));
    on_surface(|_| {
        let mut m = model();
        m.release = 569;
        m.network.routes.push(Choice {
            id: "vpn".into(),
            label: "Radmin VPN".into(),
        });
        m.network.selected = "vpn".into();
        m.network.status = "Сеть доступна. Steam подключён.".into();
        m.steam_name = Some("Игрок".into());
        m.recommended_gb = Some(8);
        if capture.is_some() {
            m.background = reference_background();
            m.changelog = history(569);
        }
        for (w, h, dpi) in [
            (804., 521., 1f32),
            (1024., 694., 1.25),
            (820., 549., 1.5),
            (820., 549., 2.),
        ] {
            let (pw, ph) = ((w * dpi).ceil() as u32, (h * dpi).ceil() as u32);
            let (canvas, bitmap) = Canvas::offscreen(pw, ph, dpi, m.background).unwrap();
            let mut ui = Ui::new(m.clone(), channel().0);
            let draw = |ui: &mut Ui| {
                ui.draw(&canvas, w, h);
                canvas.end().unwrap();
            };
            draw(&mut ui);
            let header = hit(&ui, |k| *k == Key::Network(Open)).area;
            click(&mut ui, header);
            for amount in [0.05, 0.5, 1.] {
                ui.reveal[4].value = amount;
                draw(&mut ui);
                assert_eq!(header, hit(&ui, |k| *k == Key::Network(Open)).area);
            }
            ui.motion = false;
            ui.tick();
            draw(&mut ui);
            assert!(hit(&ui, |k| *k == Key::Library).enabled);
            if let Some(out) = &capture {
                dump_png(&bitmap, pw, ph, out, &format!("expanded-{dpi}"));
            }
            ui.wheel(header.x, header.y, -30.);
            draw(&mut ui);
            let world = hit(&ui, |k| *k == Key::Section(0));
            click(&mut ui, world.area);
            ui.tick();
            draw(&mut ui);
            assert!(ui.expanded[0] && ui.network.visible());
            assert_eq!(world.area, hit(&ui, |k| *k == Key::Section(0)).area);
            ui.wheel(header.x, header.y, 30.);
            draw(&mut ui);
            click(&mut ui, header);
            ui.tick();
            draw(&mut ui);
            assert!(ui.expanded[0] && !ui.network.visible());
        }
    });
}

#[test]
fn file_route_and_speed_survive_fold_and_scale() {
    on_surface(|_| {
        for scale in [1., 1.25, 1.5, 2.] {
            let (canvas, _bitmap) =
                Canvas::offscreen((824. * scale) as u32, (1100. * scale) as u32, scale, &[])
                    .unwrap();
            let (tx, _rx) = channel();
            let mut ui = Ui::new(model(), tx);
            for expanded in [false, true] {
                for i in 0..3 {
                    ui.expanded[i] = expanded;
                    ui.reveal[i].value = if expanded { 1. } else { 0. };
                    ui.section_fade[i].value = ui.reveal[i].value;
                    let stats = &mut ui.model.file_stats[i];
                    stats.route = [
                        "Wi-Fi",
                        "Steam",
                        "Очень длинное имя беспроводного сетевого адаптера",
                    ][i]
                        .into();
                    stats.speed = "12,3 МБ/с".into();
                    stats.fraction = 0.5;
                    stats.sending = i != 1;
                }
                ui.draw(&canvas, 824., 1100.);
                for i in 0..3 {
                    let tip = &hit(&ui, |key| *key == Key::Section(i)).tip;
                    assert!(
                        tip.contains(&ui.model.file_stats[i].route) && tip.contains("12,3 МБ/с")
                    );
                }
            }
        }
    });
}
#[test]
fn progress_stays_inside_all_four_rounded_tracks() {
    on_surface(|_| {
        for scale in [1., 1.25, 1.5, 2.] {
            for width in [824., 1217.] {
                check_progress_tracks(width, scale);
            }
        }
    });
}

fn check_progress_tracks(width: f32, scale: f32) {
    let height = 920.;
    let (pw, ph) = ((width * scale) as u32, (height * scale) as u32);
    let (canvas, bitmap) = Canvas::offscreen(pw, ph, scale, &[]).unwrap();
    let (tx, _rx) = channel();
    let mut ui = Ui::new(model(), tx);
    ui.model.preparing = true;
    for i in 0..2 {
        ui.expanded[i] = true;
        ui.reveal[i].value = 1.;
        ui.section_fade[i].value = 1.;
    }
    let draw_frame = |ui: &mut Ui, value: f32, x: f32| {
        ui.time = (x + 120.) / 145.;
        for bar in [
            &mut ui.model.play,
            &mut ui.model.update,
            &mut ui.model.world_transfer,
            &mut ui.model.pack_transfer,
        ] {
            bar.fraction = Some(value);
        }
        ui.draw(&canvas, width, height);
        canvas.end().unwrap();
        let mut data = vec![0u8; (pw * ph * 4) as usize];
        unsafe {
            bitmap
                .CopyPixels(std::ptr::null(), pw * 4, &mut data)
                .unwrap();
        }
        data
    };
    let base = draw_frame(&mut ui, 0., 0.);
    let before_button = |x: f32, b: Rect| rect(x, b.y, b.x - 8. - x, b.h).inset(1., 1.);
    let transfer = |i| {
        before_button(
            40.,
            hit(
                &ui,
                |k| matches!(k, Key::Send { section, .. } if *section == i),
            )
            .area,
        )
    };
    let tracks = [
        hit(&ui, |k| *k == Key::Play).area,
        before_button(24., hit(&ui, |k| *k == Key::Update).area),
        transfer(0),
        transfer(1),
    ];
    for (index, t) in tracks.into_iter().enumerate() {
        assert!(t.h >= 34. && t.w > 120.);
        let radius = if index == 0 { 8. } else { 7.5 };
        for (fraction, x) in [
            (-1., Some(-116.)),
            (-1., Some(-60.)),
            (-1., Some(t.w - 60.)),
            (-1., Some(t.w - 4.)),
            (-1., None),
            (0.01, None),
            (0.5, None),
            (1., None),
        ] {
            ui.motion = x.is_some();
            let frame = draw_frame(&mut ui, fraction, x.unwrap_or_default());
            let mut painted = false;
            for py in (t.y * scale).floor() as u32..(t.bottom() * scale).ceil() as u32 {
                for px in (t.x * scale).floor() as u32..(t.right() * scale).ceil() as u32 {
                    let pos = ((py * pw + px) * 4) as usize;
                    if frame[pos..pos + 4] == base[pos..pos + 4] {
                        continue;
                    }
                    let u = (px as f32 + 0.5) / scale;
                    let v = (py as f32 + 0.5) / scale;
                    let dx = radius - (u - t.x).min(t.right() - u);
                    let dy = radius - (v - t.y).min(t.bottom() - v);
                    // Ignore pixels touched by antialiasing on the arc.
                    assert!(
                        dx <= 0. || dy <= 0. || dx.hypot(dy) <= radius + 1. / scale,
                        "bar {index}, width {width}, scale {scale}, fraction {fraction}, x {x:?}, leaked at {px},{py}"
                    );
                    painted = true;
                }
            }
            assert!(painted, "missing progress on bar {index}");
        }
    }
}
