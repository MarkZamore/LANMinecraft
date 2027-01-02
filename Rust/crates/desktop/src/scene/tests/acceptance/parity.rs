//! Behaviour preserved from the archived WPF controls, exercised on native hit boxes.
use super::*;

fn frame(ui: &mut Ui, c: &Canvas, w: f32, h: f32) {
    ui.draw(c, w, h);
    c.end().unwrap();
}

fn near(a: f32, b: f32) {
    assert!((a - b).abs() < 0.01, "{a} != {b}");
}

fn aligned(a: Rect, b: Rect) {
    near(a.x, b.x);
    near(a.y, b.y);
    near(a.w, b.w);
    near(a.h, b.h);
}

fn area(ui: &Ui, key: Key) -> Rect {
    hit(ui, |id| *id == key).area
}

#[test]
fn mod_tree_reverses_from_current_progress_and_discards_finished_clocks() {
    let mut ui = Ui::new(model(), channel().0);
    let start = ui.last;
    let toggle = Key::Node("group/mod".into());
    ui.activate(toggle.clone());
    ui.tick_at(start + Duration::from_millis(60));
    let progress = ui.transitions["group/mod"];
    assert!((progress - 0.5).abs() < 0.001);
    ui.activate(toggle.clone());
    assert_eq!(ui.transitions["group/mod"], progress);
    ui.tick_at(start + Duration::from_millis(90));
    assert!(ui.transitions["group/mod"] < progress);
    ui.tick_at(start + Duration::from_millis(240));
    assert!(ui.transitions.is_empty() && ui.open.is_empty());
    ui.activate(toggle);
    ui.tick_at(start + Duration::from_millis(400));
    assert!(ui.transitions.is_empty() && ui.open.contains("group/mod"));
}

#[test]
fn marquee_tracks_visible_overflow_and_stops_during_edit() {
    on_surface(|c| {
        let mut ui = Ui::new(
            Model {
                name: "Ш".repeat(16),
                ..model()
            },
            channel().0,
        );
        ui.name = "Длинный никнейм ".repeat(12);
        draw(&mut ui, c, 824.);
        assert!(ui.marquee);
        ui.activate(Key::Library);
        draw(&mut ui, c, 824.);
        assert!(!ui.marquee);
        ui.activate(Key::Library);
        draw(&mut ui, c, 824.);
        assert!(ui.marquee);
        ui.activate(Key::Save);
        draw(&mut ui, c, 824.);
        assert!(ui.editing && !ui.marquee);
        ui.deactivate();
        ui.update(model());
        ui.editing = false;
        ui.name = "Иван".into();
        draw(&mut ui, c, 824.);
        assert!(!ui.marquee);
    });
}

#[test]
fn suspended_frame_is_capped_for_travel_and_spring() {
    for at_end in [false, true] {
        let simulate = |dt| {
            let offset = if at_end { 240. } else { 0. };
            let mut scroll = Scroll {
                offset,
                target: offset,
                max: 240.,
                ..Default::default()
            };
            scroll.wheel(-2., true);
            assert!(scroll.advance(dt));
            (scroll.offset, scroll.bounce, scroll.speed)
        };
        assert_eq!(simulate(60.), simulate(0.25));
        assert_ne!(simulate(0.01), simulate(0.25));
    }
}

#[test]
fn new_toast_supersedes_a_fade_without_dismissing_the_replacement() {
    let mut ui = Ui::new(model(), channel().0);
    let message = |sequence| Model {
        message: Some(Message {
            sequence,
            title: "Мир открыт".into(),
            detail: "Друг".into(),
            buttons: vec![],
            toast: true,
            default_button: None,
        }),
        ..model()
    };
    ui.update(message(1));
    ui.time = 7.2;
    assert!((0.1..0.9).contains(&ui.toast_phase().0));
    ui.update(message(2));
    let now = ui.last;
    ui.tick_at(now + Duration::from_millis(240));
    assert_eq!(ui.toast.as_ref().unwrap().sequence, 2);
    assert_eq!(ui.toast_phase(), (1., 0.));
    ui.time = ui.toast_start + 7.4;
    ui.tick_at(now + Duration::from_millis(250));
    assert!(ui.toast.is_none());
}

#[test]
fn launcher_columns_scrollbar_and_dropdown_follow_the_native_viewport() {
    on_surface(|_| {
        for scale in [1., 1.25, 1.5, 2.] {
            let (c, _image) =
                Canvas::offscreen((1120. * scale) as u32, (760. * scale) as u32, scale, &[])
                    .unwrap();
            let mut ui = Ui::new(
                Model {
                    steam_name: Some("Игрок Steam".into()),
                    maintenance: "100%".into(),
                    selected_pack: "b".into(),
                    ..model()
                },
                channel().0,
            );
            ui.motion = false;
            for (w, h) in [(824., 560.), (1120., 760.), (824., 560.)] {
                frame(&mut ui, &c, w, h);
                let play = area(&ui, Key::Play);
                let library = area(&ui, Key::Library);
                let body = ui.scroll[0].clip;
                let steam = area(&ui, Key::Steam);
                let update = area(&ui, Key::Update);
                let combo = area(&ui, Key::Combo(0));
                assert!((body.w - 2. * steam.w).abs() <= 2. / scale);
                assert!((library.x - play.right() - 8.).abs() < 0.01);
                assert!((play.w - (body.w - 8.) * 0.6).abs() <= 1. / scale);
                assert!((steam.x - body.right() - 24.).abs() < 0.01);
                near(steam.x, ui.scroll[1].clip.x);
                assert!((steam.w - ui.scroll[1].clip.w).abs() < 0.01);
                assert!(c.metrics(&ui.model.steam_status(), Font::Body, 4096.).0 < steam.w);
                assert!(
                    c.metrics("Лучше TLauncher (Уборка... 100%)", Font::Body, 4096.)
                        .0
                        < body.w
                );
                near(area(&ui, Key::Save).x, library.x);
                assert!((combo.right() - play.right()).abs() < 0.01);
                assert_eq!(ui.selected[0], "b");
                assert_eq!(ui.scroll[0].max, 0.);
                for i in 0..3 {
                    assert!(area(&ui, Key::Section(i)).h >= 35.99);
                    ui.activate(Key::Section(i));
                }
                ui.tick();
                frame(&mut ui, &c, w, h);
                let bar = ui.scroll[0].track;
                near(bar.y, play.y);
                near(bar.bottom(), body.bottom());
                assert!(bar.x > body.right() && bar.right() < steam.x);
                assert!(ui.scroll[0].max > 36.);
                ui.activate(Key::Combo(0));
                aligned(ui.dropdown_anchor().unwrap().0, combo);
                ui.wheel(combo.x, combo.y, -1.);
                near(ui.scroll[0].offset, 0.);
                ui.activate(Key::Combo(0));
                ui.wheel(combo.x, combo.y, -1.);
                frame(&mut ui, &c, w, h);
                near(area(&ui, Key::Combo(0)).y, combo.y - 36.);
                ui.wheel(body.x, body.y, -100.);
                frame(&mut ui, &c, w, h);
                near(ui.scroll[0].offset, ui.scroll[0].max);
                assert!((area(&ui, Key::Draft).h - 120.).abs() < 0.01);
                aligned(area(&ui, Key::Update), update);
                aligned(area(&ui, Key::Play), play);
                aligned(area(&ui, Key::Steam), steam);
                ui.wheel(body.x, body.y, 100.);
                for i in 0..3 {
                    ui.activate(Key::Section(i));
                }
                ui.tick();
            }
        }
    });
}

#[test]
fn catalog_cards_and_scroll_remain_reachable_while_busy() {
    on_surface(|_| {
        let bytes: Arc<[u8]> = {
            let zip = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../Program/LibrarySeed/all-the-mods-10.zip");
            let mut archive = zip::ZipArchive::new(std::fs::File::open(zip).unwrap()).unwrap();
            let mut preview = Vec::new();
            archive
                .by_name("preview.jpg")
                .unwrap()
                .read_to_end(&mut preview)
                .unwrap();
            preview.into()
        };
        let cards: Vec<_> = (0..6)
            .map(|i| Card {
                id: format!("pack-{i}"),
                name: format!("Сборка {i}"),
                group: "Личные".into(),
                summary: "Описание сборки".into(),
                version: "1.20.1".into(),
                preview: bytes.clone(),
                ..Default::default()
            })
            .collect();
        for scale in [1., 1.25, 1.5, 2.] {
            let (mut c, _image) =
                Canvas::offscreen((824. * scale) as u32, (560. * scale) as u32, scale, &[])
                    .unwrap();
            let mut ui = Ui::new(
                Model {
                    library: cards[..1].to_vec().into(),
                    ..model()
                },
                channel().0,
            );
            ui.motion = false;
            ui.activate(Key::Library);
            frame(&mut ui, &c, 824., 560.);
            let first = area(&ui, Key::Card(0));
            assert_eq!(ui.scroll[2].max, 0.);
            for running in [false, true] {
                ui.update(Model {
                    library: cards.clone().into(),
                    running,
                    preparing: !running,
                    ..model()
                });
                frame(&mut ui, &c, 824., 560.);
                aligned(area(&ui, Key::Card(0)), first);
                assert!(ui.scroll[2].max > 0.);
                ui.wheel(first.x, first.y, -100.);
                frame(&mut ui, &c, 824., 560.);
                c.settle();
                frame(&mut ui, &c, 824., 560.);
                let last = hit(&ui, |k| *k == Key::Card(5));
                assert!(last.enabled && (last.area.h - first.h).abs() < 0.01);
                assert!((ui.scroll[2].clip.bottom() - last.area.bottom()).abs() < 0.01);
                click(&mut ui, last.area);
                assert_eq!(ui.card.as_deref(), Some("pack-5"));
                ui.activate(Key::Back);
                ui.wheel(first.x, first.y, 100.);
            }
            ui.activate(Key::Library);
            frame(&mut ui, &c, 824., 560.);
            assert_eq!(ui.scroll[0].max, 0.);
            assert!(ui.hit.iter().all(|h| h.id != Key::Bar(0)));
        }
    });
}

#[test]
fn short_work_area_stacks_world_buttons_and_scrolls_to_decline() {
    on_surface(|c| {
        let mut ui = Ui::new(model(), channel().0);
        ui.motion = false;
        ui.notice = Some(Message {
            sequence: 1,
            title: "Принять мир от друга?".into(),
            detail: "Длинное описание мира. ".repeat(24),
            buttons: vec!["Принять".into(), "Отказаться".into()],
            default_button: Some(1),
            toast: false,
        });
        for (w, stacked) in [(212., true), (640., false)] {
            ui.wheel(0., 0., 1000.);
            ui.draw_secondary(c, w, 188.);
            c.end().unwrap();
            assert!(ui.scroll[5].max > 0.);
            ui.wheel(0., 0., -1000.);
            ui.draw_secondary(c, w, 188.);
            c.end().unwrap();
            let yes = area(&ui, Key::Answer(0));
            let no = area(&ui, Key::Answer(1));
            assert!(yes.h >= 36. && no.h >= 36. && no.bottom() <= 188.);
            if stacked {
                near(yes.x, no.x);
                near(yes.bottom() + 8., no.y);
            } else {
                near(yes.y, no.y);
                near(yes.right() + 8., no.x);
            }
        }
    });
}

#[test]
fn report_ack_clears_only_submitted_draft_and_errors_preserve_text() {
    on_surface(|c| {
        for (success, edited) in [(true, true), (true, false), (false, false)] {
            let (mut ui, rx) = transfers(2);
            ui.selected[5] = "a".into();
            ui.model.can_send_report = false;
            draw(&mut ui, c, 900.);
            assert!(!hit(&ui, |k| *k == ui.send_key(2)).enabled);
            ui.model.can_send_report = true;
            draw(&mut ui, c, 900.);
            let send = area(&ui, ui.send_key(2));
            click(&mut ui, send);
            assert!(
                matches!(rx.try_recv(),Ok(Action::SendReport{peer,text}) if peer=="a" && text=="текст")
            );
            if edited {
                ui.draft = "новый черновик".into();
            }
            ui.update(Model {
                reports_delivered: u64::from(success),
                message: Some(Message {
                    sequence: 1,
                    title: if success {
                        "Отправлено"
                    } else {
                        "Ошибка"
                    }
                    .into(),
                    detail: String::new(),
                    buttons: vec!["Закрыть".into()],
                    default_button: Some(0),
                    toast: false,
                }),
                ..ui.model.clone()
            });
            assert_eq!(
                ui.draft,
                if edited {
                    "новый черновик"
                } else if success {
                    ""
                } else {
                    "текст"
                }
            );
            assert!(ui.notice.is_some());
            ui.request_close();
            assert!(matches!(
                rx.try_recv(),
                Ok(Action::Answer {
                    sequence: 1,
                    button: None
                })
            ));
            assert!(!ui.close);
        }
    });
}
