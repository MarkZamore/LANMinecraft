use super::*;
use crate::startup::StartupTrace;
use serde_json::{Value, json};

/// Run the application controller against a real on-disk profile. Do not
/// initialize the HWND, start the SDK, contact GitHub or start a JVM.
struct Profile(PathBuf);
impl Profile {
    fn create(label: &str) -> Result<Self> {
        let root = std::env::current_exe()?
            .parent()
            .unwrap()
            .join(format!("Профиль {label} {}", std::process::id()));
        fs::create_dir(&root)?;
        let profile = Self(root);
        let settings = json!({
            "schemaVersion":12, "playerName":"Игрок", "previousPlayerName":"Old",
            "clientRelativePath":"Мой клиент", "maxMemoryGb":2, "memoryIsGlobal":true,
            "addedPackRelativePaths":[], "hiddenPackRelativePaths":[],
            "selectedWorldRelativePath":"Старый мир", "futureField":{"test":true}
        });
        write_atomic(
            &profile.0.join("Minecraft/Personal/settings.json"),
            &serde_json::to_vec(&settings)?,
        )?;
        write_atomic(
            &profile.0.join("Minecraft/Personal/time.json"),
            br#"{"old":9001}"#,
        )?;
        fs::create_dir_all(profile.0.join("Minecraft/Packs/Мой клиент/mods"))?;
        Ok(profile)
    }
    fn open(&self, running: bool) -> Result<Controller> {
        let (app, _) = load_controller(
            &self.0,
            &self.0,
            &self.0.join("background.png"),
            running,
            running,
            StartupTrace::begin(),
        )?;
        Ok(app)
    }
}
impl Drop for Profile {
    fn drop(&mut self) {
        // The profile is created exclusively by create_dir above. Never
        // follow an unexpected junction left by the code under test.
        fn clear(path: &Path) -> std::io::Result<()> {
            use std::os::windows::fs::MetadataExt;
            let info = fs::symlink_metadata(path)?;
            assert_eq!(info.file_attributes() & 0x400, 0);
            if !info.is_dir() {
                return fs::remove_file(path);
            }
            for entry in fs::read_dir(path)? {
                clear(&entry?.path())?
            }
            fs::remove_dir(path)
        }
        assert_eq!(self.0.parent(), std::env::current_exe().unwrap().parent());
        clear(&self.0).unwrap();
    }
}

#[tokio::test]
async fn existing_558_profile_roundtrips_without_steam() -> Result<()> {
    let profile = Profile::create("офлайн")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    app.reload()?;
    app.refresh();
    assert_eq!(app.model.name, "Игрок");
    assert_eq!(app.model.selected_pack, "Мой клиент");
    assert!(app.model.selected_pack_installed);
    assert!(!app.model.can_play && app.model.can_change_library);
    app.action(Action::Play {
        editing_name: false,
    })?;
    assert!(!app.model.preparing);
    app.action(Action::SaveName("FreshName".into()))?;
    app.action(Action::SetMemory(1))?;
    app.action(Action::Close)?;
    assert!(app.selection_cancel.load(Ordering::Acquire));
    app.action(Action::SaveName("LateEdit".into()))?;
    drop(app);
    let app = profile.open(false)?;
    assert_eq!(app.model.name, "FreshName");
    assert_eq!(app.settings.get("previousPlayerName"), "Игрок");
    assert_eq!(app.model.memory_gb, 1);
    assert_eq!(app.settings.data["futureField"]["test"], Value::Bool(true));
    assert_eq!(app.member.added_pack_relative_paths, Some(vec![]));
    assert_eq!(
        fs::read(app.mc.join("Personal/time.json"))?,
        br#"{"old":9001}"#
    );
    Ok(())
}

#[tokio::test]
async fn commands_between_frames_recheck_permissions_without_consuming_toasts() -> Result<()> {
    let profile = Profile::create("двойное действие")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    app.reload()?;
    app.refresh();
    assert!(app.model.can_remove_pack);
    app.toast("Статус".into(), "Первое".into());
    app.model.can_play = true;
    app.model.preparing = true;
    app.action(Action::Play {
        editing_name: false,
    })?;
    assert!(!app.model.can_play);
    assert_eq!(app.tasks, 0);
    app.model.preparing = false;
    app.refresh_permissions();
    assert!(app.model.can_remove_pack);
    app.sending = true;
    app.action(Action::RemovePack(app.model.selected_pack.clone()))?;
    assert_eq!(app.prompts.len(), 1);
    assert!(app.prompts[0].message.toast);
    assert!(!app.model.can_remove_pack);
    Ok(())
}

#[tokio::test]
async fn truncated_settings_are_preserved_and_newer_settings_refused() -> Result<()> {
    let profile = Profile::create("оборванный JSON")?;
    let file = profile.0.join("Minecraft/Personal/settings.json");
    let newer = br#"{"schemaVersion":13,"futureField":123}"#;
    write_atomic(&file, newer)?;
    assert!(profile.open(false).is_err());
    assert_eq!(fs::read(&file)?, newer);
    let broken = b"\xef\xbb\xbf{\"schemaVersion\":12,\"playerName\":\"A";
    write_atomic(&file, broken)?;
    let app = profile.open(false)?;
    assert_eq!(app.prompts.len(), 1);
    let backups = app.mc.join("Personal/Backups");
    let copy = fs::read_dir(&backups)?.next().unwrap()?.path();
    assert_eq!(fs::read(copy)?, broken);
    assert_eq!(app.settings.data["schemaVersion"], 12);
    drop(app);
    assert!(profile.open(false)?.prompts.is_empty());
    assert_eq!(fs::read_dir(backups)?.count(), 1);
    Ok(())
}

#[tokio::test]
async fn moving_a_closed_profile_keeps_internal_paths_and_global_data() -> Result<()> {
    let mut profile = Profile::create("до перемещения")?;
    let mut app = profile.open(false)?;
    let files = [
        ("Worlds/Мой клиент/Мой мир/level.dat", "QA level"),
        (
            "Personal/Instances/Мой клиент/options.txt",
            "key_jump:key.keyboard.space",
        ),
        ("Packs/Мой клиент/resourcepacks/пак.zip", "QA pack"),
        (
            "Packs/Мой клиент/launcher/controls-preset.txt",
            "key_jump:key.keyboard.space",
        ),
        ("Personal/Профиль/скин.png", "QA path"),
    ];
    for (relative, text) in files {
        write_atomic(&app.mc.join(relative), text.as_bytes())?;
    }
    let skin = app.mc.join(files[4].0);
    app.settings.set_skin_source(&app.mc, &skin)?;
    app.catalog_ready = true;
    app.reload()?;
    let saved = fs::read(app.mc.join("Personal/settings.json"))?;
    drop(app);
    let destination = profile
        .0
        .with_file_name(format!("Перенос с пробелами {}", std::process::id()));
    fs::rename(&profile.0, &destination)?;
    let original = std::mem::replace(&mut profile.0, destination);
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    app.reload()?;
    assert_eq!(app.model.name, "Игрок");
    assert_eq!(app.model.selected_world, r"Мой клиент\Мой мир");
    assert_eq!(app.settings.skin_source(&app.mc), app.mc.join(files[4].0));
    assert_eq!(app.settings.data["futureField"]["test"], true);
    assert_eq!(fs::read(app.mc.join("Personal/settings.json"))?, saved);
    assert_eq!(playtime::read(&app.root)?.total, 9001);
    for (relative, text) in files {
        assert_eq!(fs::read(app.mc.join(relative))?, text.as_bytes());
    }
    assert!(!original.try_exists()?);
    let outside = profile.0.join("external.png");
    app.settings.set_skin_source(&app.mc, &outside)?;
    assert_eq!(app.settings.skin_source(&app.mc), outside);
    assert!(app.settings.data.get("skinRelativePath").is_none());
    Ok(())
}

#[tokio::test]
async fn live_lists_follow_disk_without_rewriting_an_unchanged_selection() -> Result<()> {
    let profile = Profile::create("изменения на диске")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    app.reload()?;
    app.changed = false;
    let generation = app.generation;
    fs::create_dir_all(app.mc.join("Packs/Новая сборка/mods"))?;
    let level = app.mc.join("Worlds/Новая сборка/Мой мир/level.dat");
    write_atomic(&level, b"test marker")?;
    app.tick();
    assert!(app.scan_error.is_none(), "{:?}", app.scan_error);
    assert!(app.changed);
    assert_eq!(app.model.personal.len(), 2);
    assert_eq!(app.model.selected_pack, "Мой клиент");
    assert_eq!(app.generation, generation);
    assert_eq!(app.model.selected_world, r"Новая сборка\Мой мир");
    assert_eq!(
        profile.open(false)?.model.selected_world,
        app.model.selected_world
    );
    app.changed = false;
    app.tick();
    assert!(!app.changed);
    fs::remove_file(level)?;
    app.tick();
    assert!(app.model.worlds.is_empty() && app.model.selected_world.is_empty());
    assert_eq!(
        app.settings.get("selectedWorldRelativePath"),
        r"Новая сборка\Мой мир"
    );
    Ok(())
}

#[tokio::test]
async fn hidden_personal_pack_can_still_be_sent_and_installed_pack_wins_fallback() -> Result<()> {
    let profile = Profile::create("скрытая")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    let offered = app.catalog.packs.first().unwrap().relative_path.clone();
    app.member.add(&offered);
    app.member.client_relative_path = "Больше нет".into();
    app.model.selected_pack.clear();
    app.reload()?;
    assert_eq!(app.model.selected_pack, "Мой клиент");
    assert!(app.installed);
    assert!(app.member.remove("Мой клиент"));
    app.reload()?;
    assert_eq!(app.model.selected_pack, offered);
    assert!(!app.installed);
    assert_eq!(app.model.packs.len(), 1);
    assert_eq!(app.model.personal.len(), 1);
    assert_eq!(app.model.personal[0].id, "Мой клиент");
    Ok(())
}

#[tokio::test]
async fn active_game_defers_prepared_update_and_blocks_edits() -> Result<()> {
    let profile = Profile::create("игра")?;
    let mut app = profile.open(true)?;
    app.catalog_ready = true;
    app.reload()?;
    app.refresh();
    assert!(app.install && app.restart);
    assert!(!app.model.can_update && !app.model.can_change_library && !app.model.can_remove_pack);
    let before = app.settings.data.clone();
    app.action(Action::SaveName("Ignored".into()))?;
    app.action(Action::SetMemory(1))?;
    app.action(Action::RemovePack(app.model.selected_pack.clone()))?;
    assert_eq!(app.settings.data, before);
    assert!(app.prompts.is_empty());
    assert!(!app.closing);
    Ok(())
}

#[tokio::test]
async fn pending_update_can_restart_after_a_failed_launch() -> Result<()> {
    let profile = Profile::create("неудачный запуск")?;
    let mut app = profile.open(false)?;
    app.install = true;
    app.model.preparing = true;
    app.action(Action::Update)?;
    assert!(app.restart && !app.closing);
    app.model.preparing = false;
    app.launch_failed(anyhow::anyhow!("CreateProcess test refusal"))?;
    assert!(app.closing && app.model.close && app.install && app.restart);
    assert!(app.prompts.is_empty());
    assert!(
        fs::read_to_string(app.mc.join("Personal/Logs/logs.log"))?
            .contains("CreateProcess test refusal")
    );
    Ok(())
}

#[tokio::test]
async fn native_launch_failure_logs_diagnostics_before_showing_short_advice() -> Result<()> {
    let profile = Profile::create("отказ памяти")?;
    let mut app = profile.open(false)?;
    let failure = anyhow::anyhow!("DOS error/errno=1455").context(lm_runtime::MemoryIssue::Native);
    app.launch_failed(failure)?;
    assert!(!app.closing);
    let message = &app.prompts.back().unwrap().message;
    assert_eq!(message.title, "Недостаточно оперативной памяти");
    assert!(!message.detail.contains("1455"));
    assert!(fs::read_to_string(app.mc.join("Personal/Logs/logs.log"))?.contains("1455"));
    Ok(())
}

#[tokio::test]
async fn stale_dialog_acknowledgement_cannot_apply_to_a_new_request() -> Result<()> {
    let profile = Profile::create("запрос")?;
    let mut app = profile.open(false)?;
    for _ in 0..2 {
        app.ask(
            "Вопрос",
            "",
            &["Да", "Нет"],
            Some(1),
            |a, button| {
                a.sending = button == Some(0);
                Ok(())
            },
        );
    }
    let first = app.prompts[0].message.sequence;
    let next = app.prompts[1].message.sequence;
    app.dismiss_sequence(first);
    app.action(Action::Answer {
        sequence: first,
        button: Some(0),
    })?;
    assert!(!app.sending);
    assert_eq!(app.prompts.len(), 1);
    app.action(Action::Answer {
        sequence: next,
        button: Some(0),
    })?;
    assert!(app.sending);
    assert!(app.prompts.is_empty());
    Ok(())
}
