use super::*;
use std::{io::Read, path::PathBuf, sync::mpsc::channel};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

mod acceptance;

fn model() -> Model {
    let options = |s: &str| {
        vec![
            Choice {
                id: "a".into(),
                label: s.into(),
            },
            Choice {
                id: "b".into(),
                label: "Второй пункт".into(),
            },
        ]
    };
    Model {
        release: 558,
        name: "MarkZamore".into(),
        memory_gb: 8,
        max_memory_gb: 24,
        packs: options("Minecraft 1.21.1 NeoForge"),
        worlds: options("Мой мир"),
        peers: options("Игрок в локальной сети"),
        personal: options("Личная сборка"),
        diagnostic_peers: options("Разработчик"),
        can_play: true,
        update: Progress {
            caption: "Вы на последней версии".into(),
            ..Default::default()
        },
        ..Default::default()
    }
}
#[test]
fn play_commits_memory_and_reports_an_empty_nickname_draft() {
    let (tx, rx) = channel();
    let mut ui = Ui::new(model(), tx);
    ui.activate(Key::Save);
    ui.input("");
    assert!(ui.name.is_empty());
    ui.set_focus(Key::Memory);
    ui.memory = "10".into();
    ui.activate(Key::Play);
    assert!(matches!(rx.try_recv(), Ok(Action::SetMemory(10))));
    assert!(matches!(
        rx.try_recv(),
        Ok(Action::Play { editing_name: true })
    ));
    assert_eq!(ui.name, "MarkZamore");
    assert!(!ui.editing);
    ui.activate(Key::Play);
    assert!(matches!(
        rx.try_recv(),
        Ok(Action::Play {
            editing_name: false
        })
    ));
}

#[test]
fn accepted_pack_reveals_progress_from_library_once() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    {
        let (canvas, _) = Canvas::offscreen(820, 560, 1., &[]).unwrap();
        let mut ui = Ui::new(model(), channel().0);
        ui.motion = false;
        ui.activate(Key::Section(0));
        ui.activate(Key::Library);
        let accepted = Model {
            pack_offers_accepted: 1,
            ..model()
        };
        ui.update(accepted.clone());
        assert!(ui.expanded[1] && !ui.catalog);
        for _ in 0..2 {
            assert!(ui.tick());
            ui.draw(&canvas, 820., 560.);
            canvas.end().unwrap();
        }
        let progress = ui.hit.iter().find(|h| h.id == ui.send_key(1)).unwrap();
        assert!((progress.area.h - 36.).abs() < 0.1);
        assert!(ui.scroll[0].offset > 0.);
        ui.activate(Key::Library);
        ui.update(accepted);
        assert!(ui.catalog);
    }
    unsafe {
        CoUninitialize();
    }
}

#[test]
fn dropdown_keeps_its_own_viewport_and_confirms_the_stable_id() {
    let (tx, rx) = channel();
    let mut ui = Ui::new(model(), tx);
    ui.activate(Key::Combo(0));
    ui.scroll[0].max = 500.;
    ui.scroll[4].max = 100.;
    ui.wheel(20., 20., -1.);
    assert_eq!(ui.scroll[0].target, 0.);
    assert_eq!(ui.scroll[4].target, 36.);
    ui.key(40, false, false, false);
    assert_eq!(ui.popup, None);
    assert!(matches!(rx.recv().unwrap(),Action::SelectPack(id) if id=="b"));
}
#[test]
fn dropdown_hit_testing_outside_the_client_and_click_away() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    {
        let (canvas, _) = Canvas::offscreen(260, 82, 1., &[]).unwrap();
        let (tx, rx) = channel();
        let mut ui = Ui::new(model(), tx);
        let area = rect(16., 505., 260., 82.);
        for _ in 0..3 {
            ui.activate(Key::Combo(0));
            ui.dropdown(&canvas, area);
            canvas.end().unwrap();
            ui.mouse(5., 25., true);
            ui.mouse(5., 25., false);
            assert!(!ui.list_open());
            assert!(rx.try_recv().is_err());
        }
        ui.activate(Key::Combo(0));
        ui.dropdown(&canvas, area);
        canvas.end().unwrap();
        ui.mouse(35., 566., true);
        ui.mouse(35., 566., false);
        assert!(!ui.list_open());
        assert!(matches!(rx.try_recv(), Ok(Action::SelectPack(id)) if id=="b"));
        assert!(rx.try_recv().is_err());
    }
    unsafe {
        CoUninitialize();
    }
}
#[test]
fn draft_survives_updates_and_escape_restores_name() {
    let (tx, _) = channel();
    let mut ui = Ui::new(model(), tx);
    ui.activate(Key::Save);
    ui.input("NewName");
    ui.input(" /invalid");
    ui.update(model());
    assert_eq!(ui.name, "NewName");
    ui.key(27, false, false, false);
    assert_eq!(ui.name, "MarkZamore");
    ui.draft = "sent".into();
    ui.model.can_send_report = true;
    ui.activate(ui.send_key(2));
    ui.draft.push('!');
    ui.update(Model {
        reports_delivered: 1,
        ..model()
    });
    assert_eq!(ui.draft, "sent!");
}

#[test]
fn nickname_edit_is_not_reset_by_unrelated_status_or_an_empty_draft() {
    let (tx, _) = channel();
    let mut ui = Ui::new(model(), tx);
    ui.activate(Key::Save);
    ui.update(model());
    assert!(ui.editing);
    assert_eq!(ui.selected_text(), Some("MarkZamore"));
    ui.input("");
    ui.update(model());
    assert!(ui.name.is_empty());
    ui.input("_0123456789abcde");
    ui.input("f");
    assert_eq!(ui.name, "_0123456789abcde");
    ui.key(13, false, false, false);
    ui.update(Model {
        name: ui.name.clone(),
        ..model()
    });
    assert!(!ui.editing);
}

#[test]
fn editor_ranges_survive_utf16_clipboard_undo_and_redo() {
    let (tx, _) = channel();
    let mut ui = Ui::new(model(), tx);
    ui.set_focus(Key::Draft);
    ui.input("Тест🪨!");
    ui.key(37, false, false, false);
    ui.key(37, true, false, false);
    assert_eq!(ui.selected_text(), Some("🪨"));
    ui.input("овый");
    assert_eq!(ui.draft, "Тестовый!");
    ui.key(90, false, true, false);
    assert_eq!(ui.draft, "Тест🪨!");
    ui.key(89, false, true, false);
    assert_eq!(ui.draft, "Тестовый!");
    ui.key(65, false, true, false);
    ui.input(&"🪨".repeat(2001));
    assert_eq!(ui.draft, "Тестовый!");
}

#[test]
fn memory_text_validates_as_typed_and_restores_last_value() {
    let (tx, rx) = channel();
    let mut ui = Ui::new(model(), tx);
    ui.set_focus(Key::Memory);
    ui.key(65, false, true, false);
    ui.input("abc");
    assert_eq!(ui.memory, "8");
    ui.input("9999999999999999");
    assert_eq!(ui.memory, "24");
    assert!(matches!(rx.try_recv(), Ok(Action::SetMemory(24))));
    ui.key(65, false, true, false);
    ui.input("");
    ui.key(13, false, false, false);
    assert_eq!(ui.memory, "24");
    assert!(rx.try_recv().is_err());
}
#[test]
fn first_scroll_reverses_and_stops() {
    let mut scroll = Scroll {
        max: 100.,
        ..Default::default()
    };
    scroll.wheel(-1., true);
    scroll.advance(0.016);
    assert!(scroll.offset > 0. && scroll.offset < 36.);
    scroll.wheel(2., true);
    for _ in 0..100 {
        scroll.advance(0.016);
    }
    assert!(!scroll.advance(0.016));
    assert_eq!(scroll.offset, 0.);
}

#[test]
fn viewport_bounces_only_on_arrival_and_cancels_when_locked() {
    let mut scroll = Scroll {
        max: 100.,
        ..Default::default()
    };
    scroll.wheel(-4., true);
    assert_eq!(scroll.pending, -352.);
    scroll.advance(0.016);
    assert!(scroll.offset > 0.);
    assert_eq!(scroll.bounce, 0.);
    scroll.advance(0.25);
    assert!(scroll.bounce < 0.);
    assert_eq!(scroll.pending, 0.);
    scroll.wheel(5., false);
    assert_eq!(scroll.shown(), 0.);
    scroll.wheel(1., true);
    assert_eq!(scroll.bounce, 1.5);
    assert_eq!(scroll.speed, 288.);
    scroll.cancel_motion();
    assert!(!scroll.advance(0.016));
}

#[test]
fn report_owns_its_scroll_and_respects_utf16_hit_testing() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    {
        let (canvas, _) = Canvas::offscreen(900, 940, 1., &[]).unwrap();
        let mut ui = Ui::new(model(), channel().0);
        ui.motion = false;
        ui.activate(Key::Section(2));
        ui.tick();
        ui.set_focus(Key::Draft);
        ui.input(&"Отчёт 🪨\n".repeat(20));
        ui.draw(&canvas, 900., 940.);
        canvas.end().unwrap();
        let clip = ui.scroll[6].clip;
        let anchor = ui.composition_anchor().unwrap();
        assert!(clip.contains(anchor.x, anchor.y));
        let bottom = ui.scroll[6].offset;
        assert!(bottom > 0.);
        ui.wheel(clip.x + 20., clip.y + 12., 1.);
        assert!(ui.scroll[6].offset < bottom);
        assert_eq!(ui.scroll[0].target, 0.);
        ui.key(36, false, true, false);
        ui.draw(&canvas, 900., 940.);
        canvas.end().unwrap();
        assert_eq!(ui.scroll[6].offset, 0.);
        ui.mouse(clip.x + 3., clip.y + 8., true);
        ui.mouse(clip.x + 90., clip.y + 8., false);
        assert!(ui.selected_text().is_some());
    }
    unsafe {
        CoUninitialize();
    }
}

#[test]
fn animated_section_draws_reversible_content_without_unlocking_busy_recipient() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    {
        let (canvas, _) = Canvas::offscreen(1025, 875, 1.25, &[]).unwrap();
        let mut ui = Ui::new(
            Model {
                can_send_world: true,
                unavailable_peers: vec!["a".into()],
                update: Progress {
                    caption: "Обновление".into(),
                    fraction: Some(-1.),
                    dots: true,
                },
                ..model()
            },
            channel().0,
        );
        ui.activate(Key::Section(0));
        ui.last = Instant::now() - std::time::Duration::from_millis(75);
        assert!(ui.tick());
        let phase = ui.reveal[0].value;
        assert!(phase > 0. && phase < 1.);
        ui.draw(&canvas, 820., 700.);
        canvas.end().unwrap();
        ui.activate(Key::Section(0));
        ui.last = Instant::now() - std::time::Duration::from_millis(25);
        ui.tick();
        assert!(ui.reveal[0].value > 0. && ui.reveal[0].value < phase);
        ui.motion = false;
        ui.activate(Key::Section(0));
        ui.tick();
        ui.draw(&canvas, 820., 700.);
        canvas.end().unwrap();
        assert!(ui.hit.iter().any(|h| h.id == ui.send_key(0) && !h.enabled));
        ui.selected[2] = "b".into();
        ui.draw(&canvas, 820., 700.);
        canvas.end().unwrap();
        assert!(ui.hit.iter().any(|h| h.id == ui.send_key(0) && h.enabled));
    }
    unsafe {
        CoUninitialize();
    }
}
#[test]
fn dialog_declines_by_default_and_is_consumed_once() {
    let (tx, rx) = channel();
    let mut ui = Ui::new(model(), tx);
    let m = Model {
        message: Some(Message {
            sequence: 1,
            buttons: vec!["Принять".into(), "Отказаться".into()],
            default_button: Some(1),
            ..Default::default()
        }),
        ..model()
    };
    ui.update(m.clone());
    ui.key(13, false, false, false);
    assert!(matches!(
        rx.recv().unwrap(),
        Action::Answer {
            sequence: 1,
            button: Some(1)
        }
    ));
    ui.update(m);
    assert!(ui.notice.is_none());
}

#[test]
fn removal_dialog_routes_all_choices_without_a_destructive_default() {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    for scale in [1f32, 1.25, 1.5, 2.] {
        let (canvas, _bitmap) =
            Canvas::offscreen((568. * scale) as u32, (320. * scale) as u32, scale, &[]).unwrap();
        for count in [5, 6] {
            let mut buttons = vec![
                "Убрать из списка",
                "Удалить сборку",
                "Удалить сборку с мирами",
                "Удалить все сборки",
                "Удалить все сборки с мирами",
                "Отмена",
            ];
            buttons.truncate(count);
            let msg = Message {
                title: "Удаление сборки".into(),
                detail: "Что сделать со сборкой?".into(),
                sequence: 77,
                buttons: buttons.into_iter().map(str::to_owned).collect(),
                ..Default::default()
            };
            for i in 0..count {
                let (tx, rx) = channel();
                let mut ui = Ui::new(
                    Model {
                        message: Some(msg.clone()),
                        ..model()
                    },
                    tx,
                );
                let height = ui.dialog_height(&canvas, 568.);
                assert!(height > 0. && height <= 320.);
                ui.draw_secondary(&canvas, 568., height);
                canvas.end().unwrap();
                assert_eq!(ui.hit.len(), count);
                let area = ui.hit[i].area;
                let x = area.x + area.w / 2.;
                let y = area.y + area.h / 2.;
                ui.mouse(x, y, true);
                ui.mouse(x, y, false);
                assert!(
                    matches!(rx.try_recv().unwrap(),Action::Answer{sequence:77,button:Some(index)} if index==i)
                );
                assert!(rx.try_recv().is_err());
            }
        }
    }
    unsafe {
        CoUninitialize();
    }
}

mod catalog;
fn reference_background() -> &'static [u8] {
    static PNG: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    PNG.get_or_init(|| {
        let path =
            std::env::var_os("LANMINECRAFT_UI_BACKGROUND").expect("checked Background.png path");
        std::fs::read(path).unwrap()
    })
}
fn reference_model(profile: &str) -> Model {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../Program");
    let mut m = model();
    m.background = reference_background();
    let history = std::fs::read_to_string(root.join("Changelog.md")).unwrap();
    m.changelog = history
        .split("\n## ")
        .skip(1)
        .take(12)
        .map(|s| {
            let (version, text) = s.split_once('\n').unwrap();
            (
                format!("Версия {}", version.trim()),
                text.trim().trim_start_matches("- ").to_owned(),
            )
        })
        .collect();
    catalog::setup(&mut m, &root, profile);
    m
}

mod dialogs;
fn qa_dir(name: &str) -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../artifacts/agent-runs")
        .canonicalize()
        .unwrap();
    let run = PathBuf::from(std::env::var_os("LANMINECRAFT_UI_RUN").unwrap())
        .canonicalize()
        .unwrap();
    assert!(run.starts_with(&root));
    let parent = run
        .ancestors()
        .find(|dir| dir.parent() == Some(&root))
        .unwrap();
    assert!(parent.join("RUN.json").is_file());
    let out = run.join(name);
    std::fs::create_dir(&out).unwrap();
    out
}
fn dump_png(
    bitmap: &windows::Win32::Graphics::Imaging::IWICBitmap,
    pw: u32,
    ph: u32,
    out: &std::path::Path,
    name: &str,
) {
    let mut pixels = vec![0u8; (pw * ph * 4) as usize];
    unsafe {
        bitmap
            .CopyPixels(std::ptr::null(), pw * 4, &mut pixels)
            .unwrap();
    }
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    let file = std::fs::File::create_new(out.join(format!("{name}.png"))).unwrap();
    let mut encoder = png::Encoder::new(file, pw, ph);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&pixels)
        .unwrap();
}
#[test]
#[ignore = "Renders PNGs into an explicitly named QA run. See tools/RustUiBaseline."]
fn capture_native() {
    let out = qa_dir("native");
    catalog::verify_order(out.parent().unwrap());
    let probe = std::env::var_os("LANMINECRAFT_UI_PROBE").is_some();
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
    }
    for profile in ["base", "grouped", "modules"] {
        let out = out.join(profile);
        std::fs::create_dir(&out).unwrap();
        let m = reference_model(profile);
        for (viewport, width, height) in [
            ("minimum", 804., 521.),
            ("initial", 820., 549.),
            ("maximized", 1424., 861.),
        ] {
            for scale in [1f32, 1.25, 1.5, 2.] {
                if probe && (viewport != "minimum" || scale != 1.) {
                    continue;
                }
                let (pw, ph) = (
                    (width * scale).ceil() as u32,
                    (height * scale).ceil() as u32,
                );
                let (mut canvas, bitmap) = Canvas::offscreen(pw, ph, scale, m.background).unwrap();
                canvas.prime(&m.library);
                canvas.settle();
                for mode in [
                    "collapsed",
                    "expanded",
                    "expanded-bottom",
                    "library",
                    "pack-detail",
                    "pack-mods",
                ] {
                    if profile == "modules" && !mode.starts_with("pack-") {
                        continue;
                    }
                    if profile == "grouped" && !(mode.starts_with("pack-") || mode == "library") {
                        continue;
                    }
                    let mut sample = m.clone();
                    sample.can_change_library = matches!(mode, "pack-detail" | "pack-mods");
                    if mode == "pack-mods" && profile != "modules" {
                        std::sync::Arc::make_mut(&mut sample.library)[0].added = true;
                    }
                    let mut ui = Ui::new(sample, channel().0);
                    // Use the same presentation fixture as MeasureLayout.Populate.
                    // Loaded and SelectionChanged are stripped in the WPF QA
                    // renderer, leaving the initial XAML states on screen.
                    // MeasureLayout.Populate also explicitly selects the sample player.
                    ui.selected[4] = ui.model.peers[0].id.clone();
                    let state = render::ControlState {
                        editing_name: true,
                        recommendation_enabled: false,
                        send_enabled: [true; 2],
                        progress_enabled: [false; 2],
                    };
                    ui.model.can_send_report = true;
                    ui.model.recommended_gb = Some(13);
                    ui.draft="Опишите проблему: что произошло и что должно было произойти.\nТекст сохраняется при сворачивании секции.".into();
                    if mode.starts_with("expanded") {
                        ui.expanded = [true; 3];
                        ui.motion = false;
                        ui.tick();
                    }
                    ui.catalog = matches!(mode, "library" | "pack-detail" | "pack-mods");
                    if mode.starts_with("pack-") {
                        let card = &ui.model.library[0];
                        ui.card = Some(card.id.clone());
                        let module = profile == "modules";
                        if !module || mode == "pack-mods" {
                            let (group, label) = if module {
                                (&card.libraries, "lib")
                            } else {
                                (&card.groups[0].1, "0")
                            };
                            let i = group.iter().position(|m| !m.children.is_empty()).unwrap();
                            ui.open.insert(format!("{}-{label}-{i}", card.id));
                        }
                        ui.libraries = module && mode == "pack-mods";
                        ui.motion = false;
                        ui.tick();
                    }
                    ui.draw_state(&canvas, width, height, state);
                    canvas.end().unwrap();
                    if mode == "expanded-bottom" || mode == "pack-mods" || profile == "modules" {
                        let scroll = &mut ui.scroll[if mode == "expanded-bottom" { 0 } else { 3 }];
                        scroll.offset = if mode == "pack-mods" && profile != "modules" {
                            scroll.max.min(900.)
                        } else {
                            scroll.max
                        };
                        scroll.target = scroll.offset;
                        ui.draw_state(&canvas, width, height, state);
                        canvas.end().unwrap();
                    }
                    let name = if mode == "expanded-bottom" {
                        format!("{viewport}-expanded-{scale}x-bottom")
                    } else {
                        format!("{viewport}-{mode}-{scale}x")
                    };
                    dump_png(&bitmap, pw, ph, &out, &name);
                }
            }
        }
    }
    unsafe {
        CoUninitialize();
    }
}

#[test]
fn only_a_presented_main_screen_acknowledges_completion_once() {
    let (tx, rx) = channel();
    let mut ui = Ui::new(model(), tx);
    let mut next = model();
    next.maintenance = "99%".into();
    ui.update(next.clone());
    ui.presented();
    next.maintenance = "100%".into();
    ui.update(next.clone());
    ui.catalog = true;
    ui.presented();
    assert!(rx.try_recv().is_err());
    ui.catalog = false;
    ui.presented();
    assert!(matches!(rx.try_recv(), Ok(Action::MaintenancePresented)));
    ui.update(next);
    ui.presented();
    assert!(rx.try_recv().is_err());
}
