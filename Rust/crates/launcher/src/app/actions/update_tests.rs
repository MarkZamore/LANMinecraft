use super::*;
use crate::app::tests::Profile;
use crate::startup::StartupTrace;
use update::Stage;

const MB: u64 = 1 << 20;
const TOTAL: u64 = 138 * MB;

fn controller(profile: &Profile, pending: bool) -> Result<(Controller, mpsc::Receiver<Task>)> {
    load_controller(
        &profile.0,
        &profile.0,
        &profile.0.join("background.png"),
        true,
        pending,
        StartupTrace::begin(),
    )
}

fn manifest(release: u32) -> update::Manifest {
    update::Manifest {
        schema_version: 2,
        commit_sha: format!("{release:040x}"),
        release_number: release,
        version: release.to_string(),
        published_at_utc: String::new(),
        asset_name: "LANMinecraft.exe".into(),
        sha256: "b".repeat(64),
        size_bytes: TOTAL,
    }
}

fn line(app: &Controller, expected: &str, fraction: Option<f32>, dots: bool) {
    let actual = &app.model.update;
    assert_eq!(actual.caption, expected);
    assert_eq!(actual.fraction, fraction);
    assert_eq!(actual.dots, dots);
}

#[tokio::test]
async fn events_reach_the_desktop_model_and_ready_stays_full_on_click() -> Result<()> {
    let profile = Profile::create("загрузка обновления")?;
    let (mut app, queue) = controller(&profile, false)?;
    if cfg!(feature = "self-update") {
        line(&app, "Проверка обновлений", None, true);
    }
    let mut attempt = UpdateAttempt::default();
    let start = Instant::now();
    let mut emit = |app: &mut Controller, stage, downloaded, ms| -> Result<()> {
        let event = update::Progress {
            stage,
            downloaded,
            total: TOTAL,
        };
        attempt.report(&app.tx, event, start + Duration::from_millis(ms));
        queue.try_recv()?(app)?;
        app.refresh();
        assert!(!app.model.can_update);
        Ok(())
    };
    emit(&mut app, Stage::Starting(560), 0, 0)?;
    line(&app, "Обновление 560: скачивается", Some(0.), true);
    emit(&mut app, Stage::Downloading(560), MB, 500)?;
    line(
        &app,
        "Обновление 560: 1 / 138 МБ (0 Б/с)",
        Some(1. / 138.),
        false,
    );
    emit(&mut app, Stage::Downloading(560), 24 * MB, 2000)?;
    line(
        &app,
        "Обновление 560: 24 / 138 МБ (12 МБ/с, ещё ≈ 10 с)",
        Some(24. / 138.),
        false,
    );
    emit(&mut app, Stage::Downloading(560), TOTAL, 3000)?;
    line(
        &app,
        "Обновление 560: 138 / 138 МБ (46 МБ/с)",
        Some(1.),
        false,
    );
    app.update_result(Ok(Some(manifest(560))), attempt.fetching);
    app.refresh();
    line(&app, "Обновление 560 готово к установке", Some(1.), false);
    assert!(app.model.can_update);
    app.action(Action::Update)?;
    app.refresh();
    line(&app, "Обновление 560 после выхода из игры", Some(1.), false);
    assert!(!app.model.can_update && !app.closing && app.restart);
    Ok(())
}

#[tokio::test]
async fn verified_startup_release_survives_a_failed_refresh_and_repeated_polls() -> Result<()> {
    let profile = Profile::create("готовое обновление")?;
    let (mut app, queue) = controller(&profile, true)?;
    let mut attempt = UpdateAttempt::default();
    let cached = update::Progress {
        stage: Stage::Cached(559),
        downloaded: 0,
        total: 0,
    };
    attempt.report(&app.tx, cached, Instant::now());
    attempt.report(&app.tx, cached, Instant::now());
    queue.try_recv()?(&mut app)?;
    line(&app, "Обновление 559 после выхода из игры", Some(1.), false);
    assert!(queue.try_recv().is_err());
    let newer = update::Progress {
        stage: Stage::Starting(560),
        downloaded: 0,
        total: TOTAL,
    };
    attempt.report(&app.tx, newer, Instant::now());
    attempt.report(&app.tx, cached, Instant::now());
    queue.try_recv()?(&mut app)?;
    line(&app, "Обновление 560: скачивается", Some(0.), true);
    assert!(queue.try_recv().is_err());
    app.model.running = false;
    app.model.preparing = true;
    app.update_result(Ok(Some(manifest(559))), attempt.fetching);
    app.refresh();
    line(&app, "Обновление 559 после выхода из игры", Some(1.), false);
    assert_eq!(app.target_version, 559);
    assert!(!app.model.can_update);
    Ok(())
}

#[tokio::test]
async fn repeated_checks_stay_pending_and_only_failed_downloads_name_a_version() -> Result<()> {
    let profile = Profile::create("ошибка обновления")?;
    let (mut app, queue) = controller(&profile, false)?;
    let mut attempt = UpdateAttempt::default();
    for delay in [10, 20, 30, 30] {
        app.update_result(Err(anyhow::anyhow!("manifest")), attempt.fetching);
        app.refresh();
        line(&app, "Проверка обновлений", None, true);
        assert_eq!(app.retry_seconds, delay);
        assert!(!app.model.can_update);
    }
    let first = update::Progress {
        stage: Stage::Starting(561),
        downloaded: 0,
        total: TOTAL,
    };
    attempt.report(&app.tx, first, Instant::now());
    queue.try_recv()?(&mut app)?;
    app.update_result(Err(anyhow::anyhow!("payload")), attempt.fetching);
    line(&app, "Не удалось скачать обновление 561", None, false);
    let retry = UpdateAttempt::default();
    app.update_result(Err(anyhow::anyhow!("manifest")), retry.fetching);
    line(&app, "Проверка обновлений", None, true);
    app.update_result(Ok(None), None);
    app.refresh();
    line(&app, "Вы на последней версии", None, false);
    assert!(!app.install && !app.model.can_update);
    Ok(())
}

#[tokio::test]
async fn closing_while_retry_is_queued_does_not_start_another_check() -> Result<()> {
    let profile = Profile::create("закрытие во время повтора")?;
    let (mut app, queue) = controller(&profile, false)?;
    app.retry_seconds = 0;
    app.update_result(Err(anyhow::anyhow!("offline")), None);
    app.closing = true;
    let tasks = app.tasks;
    let retry = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(task) = queue.try_recv() {
                return task;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await?;
    retry(&mut app)?;
    assert_eq!(app.tasks, tasks);
    assert!(queue.try_recv().is_err());
    assert!(!app.install);
    Ok(())
}

#[tokio::test]
async fn outage_ends_on_confirmed_manifest_with_or_without_an_update() -> Result<()> {
    let profile = Profile::create("долгая проверка обновления")?;
    for found in [false, true] {
        let (mut app, _) = controller(&profile, false)?;
        for _ in 0..16 {
            app.update_result(Err(anyhow::anyhow!("offline")), None);
            assert!(!app.install);
            line(&app, "Проверка обновлений", None, true);
        }
        assert_eq!(app.retry_seconds, 30);
        app.update_result(Ok(found.then(|| manifest(575))), None);
        assert_eq!(app.install, found);
        if found {
            line(&app, "Обновление 575 готово к установке", Some(1.), false);
        } else {
            line(&app, "Вы на последней версии", None, false);
        }
    }
    Ok(())
}
