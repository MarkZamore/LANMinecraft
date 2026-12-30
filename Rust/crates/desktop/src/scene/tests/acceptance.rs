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
