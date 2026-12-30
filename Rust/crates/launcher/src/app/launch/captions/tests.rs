use super::*;
use crate::app::load_controller;
use crate::startup::StartupTrace;
use anyhow::Result;
use std::{fs, path::PathBuf};

fn pack(done: u64, total: u64) -> Event {
    Event::Pack(lm_packs::Progress {
        message: "Загрузка сборки".into(),
        downloaded: done,
        total,
        fraction: (total > 0).then(|| done as f64 / total as f64),
    })
}

fn runtime(label: &str, unit: ProgressUnit, done: u64, total: u64) -> Event {
    Event::Runtime(lm_runtime::Progress {
        label: label.into(),
        done,
        total,
        unit,
    })
}

/// Only the controller's local profile is loaded. Never call run(), start
/// services, create a window, or prepare a real pack in this test.
#[tokio::test]
async fn pack_java_and_step_events_reach_play_through_the_controller_queue() -> Result<()> {
    use ProgressUnit::{Bytes, Steps};
    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let exe = std::env::current_exe().unwrap();
            assert_eq!(self.0.parent(), exe.parent());
            assert!(lm_io::guard_directory(&self.0).is_ok());
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
    let root = std::env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("play-captions-{}", std::process::id()));
    fs::create_dir(&root)?;
    let root = Scratch(root);
    let (mut app, queue) = load_controller(
        &root.0,
        &root.0,
        &root.0.join("background.png"),
        false,
        false,
        StartupTrace::begin(),
    )?;
    app.model.preparing = true;
    let captions = Captions::new(app.tx.clone());
    let start = Instant::now();
    let mut expect = |ms: u64, event, text: &str, fill: f32| -> Result<()> {
        captions.send_at(event, || start + Duration::from_millis(ms));
        queue.try_recv()?(&mut app)?;
        app.refresh();
        assert_eq!(app.model.play.caption, text);
        assert_eq!(app.model.play.fraction, Some(fill));
        assert_eq!(app.model.play.dots, fill < 0.);
        Ok(())
    };
    expect(0, pack(0, 0), "Проверка", -1.)?;
    expect(1, pack(0, 26 << 20), "Сборка: 0 / 26 МБ (0 Б/с)", 0.)?;
    expect(
        13001,
        pack(13 << 20, 26 << 20),
        "Сборка: 13 / 26 МБ (1 МБ/с)",
        0.5,
    )?;
    expect(13002, Event::Preparing, "Готовится к запуску", -1.)?;
    expect(
        13003,
        runtime("Java 1/2", Bytes, 0, 2048),
        "Java 1/2: 0 / 2 КБ (0 Б/с)",
        0.,
    )?;
    expect(
        14003,
        runtime("Java 1/2", Bytes, 1024, 2048),
        "Java 1/2: 1 / 2 КБ (1 КБ/с)",
        0.5,
    )?;
    expect(
        15003,
        runtime("Java 1/2", Bytes, 2048, 2048),
        "Java 1/2: 2 / 2 КБ (1 КБ/с)",
        1.,
    )?;
    expect(15004, runtime("Java 2/2", Steps, 0, 0), "Java 2/2", -1.)?;
    expect(
        15005,
        runtime("Проверка адаптера", Steps, 1, 4),
        "Проверка адаптера",
        0.25,
    )?;
    expect(
        15006,
        runtime("Готовится к запуску", Steps, 1, 1),
        "Готовится к запуску",
        1.,
    )?;
    Ok(())
}

#[test]
fn retry_and_loader_switch_restart_speed_even_during_ui_throttling() {
    let mut state = State::default();
    let start = Instant::now();
    let mut sample = |ms, label, done| {
        state
            .render(
                runtime(label, ProgressUnit::Bytes, done, 900),
                start + Duration::from_millis(ms),
            )
            .map(|p| p.caption)
    };
    assert_eq!(
        sample(0, "Minecraft", 0).unwrap(),
        "Minecraft: 0 / 900 Б (0 Б/с)"
    );
    assert!(sample(10, "Minecraft", 100).is_none());
    assert_eq!(
        sample(1000, "Minecraft", 400).unwrap(),
        "Minecraft: 400 / 900 Б (400 Б/с)"
    );
    assert_eq!(
        sample(1001, "Minecraft", 0).unwrap(),
        "Minecraft: 0 / 900 Б (0 Б/с)"
    );
    assert_eq!(
        sample(2001, "Minecraft", 500).unwrap(),
        "Minecraft: 500 / 900 Б (500 Б/с)"
    );
    assert_eq!(
        sample(2002, "NeoForge", 500).unwrap(),
        "NeoForge: 500 / 900 Б (0 Б/с)"
    );
    assert_eq!(
        sample(2003, "NeoForge", 901).unwrap(),
        "NeoForge: 900 / 900 Б (0 Б/с)"
    );
}

#[test]
fn unverified_last_byte_of_a_large_pack_does_not_fill_the_bar() {
    let mut state = State::default();
    let now = Instant::now();
    let total = 1u64 << 30;
    let pending = state.render(pack(total - 1, total), now).unwrap();
    assert_eq!(pending.fraction, Some(1.0_f32.next_down()));
    let verified = state.render(pack(total, total), now).unwrap();
    assert_eq!(verified.fraction, Some(1.));
}

#[test]
fn discovered_file_sizes_change_the_total_without_losing_measured_speed() {
    let mut state = State::default();
    let start = Instant::now();
    let step = |done, total| runtime("Forge 2/2", ProgressUnit::Bytes, done, total);
    state.render(step(0, 512), start).unwrap();
    let p = state
        .render(step(256, 1024), start + Duration::from_secs(1))
        .unwrap();
    assert_eq!(p.fraction, Some(0.25));
    assert_eq!(
        p.caption,
        format!("Forge 2/2: 0{}3 / 1 КБ (256 Б/с)", decimal_separator())
    );
}

#[test]
fn sizes_and_rate_follow_558_compact_rounding_and_distinct_units() {
    let decimal = decimal_separator();
    assert_eq!(
        with_bytes("Сборка", 12_900_000, 479_000_000, 123. * 1048576.),
        format!("Сборка: 12{decimal}3 / 457 МБ (123 МБ/с)")
    );
    assert_eq!(
        with_bytes("Сборка", 0, 1_288_490_188, 1280.),
        format!("Сборка: 0 / 1{decimal}2 ГБ (1{decimal}3 КБ/с)")
    );
    assert_eq!(number(100.5), "101");
}

#[test]
fn repair_preserves_its_label_and_unknown_size_does_not_invent_bytes() {
    let mut state = State::default();
    let event = |total| {
        Event::Pack(lm_packs::Progress {
            message: "Восстановление сборки".into(),
            downloaded: 0,
            total,
            fraction: Some(0.),
        })
    };
    let now = Instant::now();
    assert_eq!(
        state.render(event(0), now).unwrap().caption,
        "Восстановление сборки"
    );
    assert_eq!(
        state.render(event(10), now).unwrap().caption,
        "Восстановление сборки: 0 / 10 Б (0 Б/с)"
    );
    let step = runtime("Java", ProgressUnit::Bytes, 123, 0);
    let p = state.render(step, now).unwrap();
    assert!(p.dots);
    assert_eq!(p.caption, "Java");
}
