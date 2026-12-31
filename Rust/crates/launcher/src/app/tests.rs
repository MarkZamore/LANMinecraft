use super::*;
use crate::startup::StartupTrace;
use serde_json::{Value, json};

/// Run the application controller against a real on-disk profile. No HWND,
/// SDK or GitHub. The optional LM_RESUME_JAVA fixture starts a waiting JVM.
pub(super) struct Profile(pub(super) PathBuf);
impl Profile {
    pub(super) fn create(label: &str) -> Result<Self> {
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
async fn play_priority_stale_manifest_cannot_disable_new_selection() -> Result<()> {
    let profile = Profile::create("проверка")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    app.startup = false;
    app.reload()?;
    app.model.checking_pack = true;
    app.refresh();
    assert_eq!(app.model.play.caption, "Проверка сборки");
    let hint = "Не удалось проверить сборку. Манифест повреждён.";
    app.launch_checked(app.generation, Some(hint.into()));
    app.refresh();
    assert_eq!(app.model.play.caption, "Сборка недоступна");
    assert_eq!(app.model.play_hint, hint);
    app.generation += 1;
    app.launch_checked(app.generation, None);
    app.launch_checked(app.generation - 1, Some(hint.into()));
    app.refresh();
    assert_eq!(app.model.play.caption, "Играть");
    assert!(app.model.play_hint.is_empty());
    Ok(())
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

fn synthetic_account(offset: u64, name: &str) -> Account {
    let id = lm_steam::SteamId::new(76_561_197_960_265_728 + offset).unwrap();
    Account::new(id, name.to_owned())
}

async fn finish_cancelled_play(app: &mut Controller, queue: &mpsc::Receiver<Task>) -> Result<()> {
    let error = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(task) = queue.try_recv() {
                if let Err(error) = task(app) {
                    break error;
                }
            } else {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    })
    .await?;
    assert_eq!(error.to_string(), "Операция отменена.");
    assert_eq!(app.tasks, 0);
    assert!(!app.model.preparing && !app.model.running);
    assert_eq!(app.model.play.caption, "Играть");
    assert!(lm_runtime::live_sessions(&app.mc)?.is_empty());
    Ok(())
}

#[tokio::test]
async fn cleared_nickname_persists_and_next_play_uses_steam_persona() -> Result<()> {
    let profile = Profile::create("пустой ник")?;
    let mut app = profile.open(false)?;
    app.action(Action::SaveName("  ".into()))?;
    assert!(app.model.name.is_empty());
    assert!(app.prompts.is_empty());
    drop(app);
    let (mut app, queue) = load_controller(
        &profile.0,
        &profile.0,
        &profile.0.join("background.png"),
        false,
        false,
        StartupTrace::begin(),
    )?;
    assert!(app.model.name.is_empty());
    assert_eq!(app.settings.get("previousPlayerName"), "Игрок");
    app.catalog_ready = true;
    app.reload()?;
    app.bind_account(Some(synthetic_account(1, "SteamName")));
    let _lease = lm_packs::maintenance_lease(&app.mc, &app.model.selected_pack)?;
    app.play(false)?;
    assert_eq!(app.model.name, "SteamName");
    app.bind_account(None);
    finish_cancelled_play(&mut app, &queue).await?;
    drop(app);
    let app = profile.open(false)?;
    assert_eq!(app.model.name, "SteamName");
    assert_eq!(app.settings.get("previousPlayerName"), "Игрок");
    Ok(())
}

#[tokio::test]
async fn steam_launch_lost_session_and_relogin_never_revive_cancelled_play() -> Result<()> {
    let profile = Profile::create("Steam прерван")?;
    let (mut app, queue) = load_controller(
        &profile.0,
        &profile.0,
        &profile.0.join("background.png"),
        false,
        false,
        StartupTrace::begin(),
    )?;
    app.catalog_ready = true;
    app.reload()?;
    let settings = app.mc.join("Personal/settings.json");
    let owner = synthetic_account(1, "PlayerOne");
    let other = synthetic_account(2, "PlayerTwo");
    // Use the Play handler directly without a Steam transport. The real
    // background job waits on our pack lease before any I/O to a source.
    let _lease = lm_packs::maintenance_lease(&app.mc, &app.model.selected_pack)?;
    app.bind_account(Some(owner.clone()));
    app.play(false)?;
    let first = app.launch_cancel.clone();
    assert!(app.model.preparing && app.tasks == 1);
    assert_eq!(
        app.launch_parameters(owner.id, &first),
        Some(("Игрок".into(), 2))
    );
    app.action(Action::SaveName("FreshName".into()))?;
    app.action(Action::SetMemory(1))?;
    let saved = fs::read(&settings)?;
    assert_eq!(
        app.launch_parameters(owner.id, &first),
        Some(("FreshName".into(), 1))
    );
    app.bind_account(None);
    assert!(first.load(Ordering::Acquire));
    assert!(app.context().is_none());
    assert!(app.launch_parameters(owner.id, &first).is_none());
    app.bind_account(Some(owner.clone()));
    assert!(app.launch_parameters(owner.id, &first).is_none());
    finish_cancelled_play(&mut app, &queue).await?;
    assert_eq!(fs::read(&settings)?, saved);

    app.play(false)?;
    let second = app.launch_cancel.clone();
    assert!(!Arc::ptr_eq(&first, &second));
    assert!(app.launch_parameters(owner.id, &first).is_none());
    assert!(app.launch_parameters(owner.id, &second).is_some());
    app.bind_account(None);
    app.bind_account(Some(other.clone()));
    assert!(second.load(Ordering::Acquire));
    assert!(app.launch_parameters(owner.id, &second).is_none());
    assert!(app.launch_parameters(other.id, &second).is_none());
    finish_cancelled_play(&mut app, &queue).await?;
    app.play(false)?;
    let third = app.launch_cancel.clone();
    assert!(app.launch_parameters(other.id, &third).is_some());
    app.action(Action::Close)?;
    assert!(third.load(Ordering::Acquire));
    assert!(app.launch_parameters(other.id, &third).is_none());
    finish_cancelled_play(&mut app, &queue).await?;
    assert_eq!(fs::read(&settings)?, saved);
    assert_eq!(
        fs::read(app.mc.join("Personal/time.json"))?,
        br#"{"old":9001}"#
    );
    drop(app);
    let app = profile.open(false)?;
    assert_eq!(app.model.name, "FreshName");
    assert_eq!(app.model.memory_gb, 1);
    assert_eq!(app.settings.get("previousPlayerName"), "Игрок");
    assert_eq!(app.settings.data["futureField"]["test"], true);
    Ok(())
}

#[tokio::test]
async fn steam_launch_final_check_uses_id_and_does_not_stop_an_active_game() -> Result<()> {
    let profile = Profile::create("Steam перед JVM")?;
    let mut app = profile.open(false)?;
    let settings = app.mc.join("Personal/settings.json");
    let saved = fs::read(&settings)?;
    let owner = synthetic_account(1, "PlayerOne");
    let other = synthetic_account(2, "PlayerTwo");
    app.bind_account(Some(owner.clone()));
    let token = app.launch_cancel.clone();
    app.model.preparing = true;
    app.bind_account(Some(synthetic_account(1, "Renamed")));
    assert_eq!(app.model.steam_name.as_deref(), Some("Renamed"));
    assert_eq!(
        app.launch_parameters(owner.id, &token),
        Some(("Игрок".into(), 2))
    );
    // Test an ID mismatch even without the normal preceding Offline event.
    app.bind_account(Some(other));
    assert!(app.launch_parameters(owner.id, &token).is_none());
    app.model.preparing = false;
    app.model.running = true;
    app.bind_account(None);
    app.bind_account(Some(owner));
    app.refresh();
    assert!(app.model.running && !app.model.can_play);
    assert!(!app.closing && !app.stop.load(Ordering::Acquire));
    assert_eq!(fs::read(&settings)?, saved);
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
async fn legacy_installation_is_rekeyed_before_selection_and_never_merged() -> Result<()> {
    let profile = Profile::create("историческое переименование")?;
    let mc = profile.0.join("Minecraft");
    let settings = mc.join("Personal/settings.json");
    let old = "TerraFirma Rebirth";
    let new = "TerraFirma Rebirth 2";
    let mut original: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    original["clientRelativePath"] = old.into();
    original["addedPackRelativePaths"] = json!([old]);
    original["selectedWorldRelativePath"] = format!(r"{old}\Мир").into();
    let bytes = serde_json::to_vec(&original)?;
    write_atomic(&settings, &bytes)?;
    let old_mod = mc.join("Packs").join(old).join("mods/test.jar");
    let collision = mc.join("Packs").join(new);
    let old_world = mc.join("Worlds").join(old).join("Мир/level.dat");
    write_atomic(&old_mod, b"original")?;
    write_atomic(&old_world, b"sentinel")?;
    fs::create_dir(&collision)?;
    assert!(profile.open(false).is_err());
    assert_eq!(fs::read(&settings)?, bytes);
    assert_eq!(fs::read(&old_mod)?, b"original");
    assert_eq!(fs::read(&old_world)?, b"sentinel");
    fs::remove_dir(&collision)?;
    for _ in 0..2 {
        let app = profile.open(false)?;
        assert_eq!(app.member.client_relative_path, new);
        assert!(app.member.contains(new));
        assert_eq!(app.model.selected_world, format!(r"{new}\Мир"));
        assert_eq!(app.settings.data["futureField"]["test"], true);
        assert_eq!(fs::read(collision.join("mods/test.jar"))?, b"original");
        assert_eq!(
            fs::read(mc.join("Worlds").join(new).join("Мир/level.dat"))?,
            b"sentinel"
        );
    }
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
async fn adding_an_offered_pack_keeps_the_installed_selection_after_restart() -> Result<()> {
    let profile = Profile::create("карточка")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    app.reload()?;
    let offered = app.catalog.packs.first().unwrap().relative_path.clone();
    app.action(Action::ToggleMembership(offered.clone()))?;
    assert!(app.member.contains(&offered));
    assert_eq!(app.model.selected_pack, "Мой клиент");
    app.action(Action::Close)?;
    drop(app);
    let app = profile.open(false)?;
    assert!(app.member.contains(&offered));
    assert_eq!(app.member.client_relative_path, "Мой клиент");
    Ok(())
}

#[tokio::test]
async fn installed_pack_with_different_folder_case_still_requires_confirmation() -> Result<()> {
    let profile = Profile::create("регистр")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    let offered = app.catalog.packs.first().unwrap().relative_path.clone();
    let folder = offered.to_lowercase();
    assert_ne!(offered, folder);
    app.member.add(&offered);
    app.member.client_relative_path.clone_from(&offered);
    app.settings.data["memoryByPack"] = json!({(offered.clone()): 6});
    app.settings.set_membership(&app.member)?;
    fs::create_dir_all(app.mc.join("Packs").join(&folder).join("mods"))?;
    app.reload()?;
    let before = app.settings.data.clone();
    app.action(Action::ToggleMembership(offered.clone()))?;
    assert_eq!(app.prompts.len(), 1);
    assert!(app.prompts[0].message.title.contains(&offered));
    app.action(Action::Answer {
        sequence: app.prompts[0].message.sequence,
        button: None,
    })?;
    assert!(app.member.contains(&offered));
    assert_eq!(app.settings.data, before);
    Ok(())
}

#[tokio::test]
async fn world_removal_reports_busy_files_and_forgets_only_explicit_deletions() -> Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let profile = Profile::create("удаление мира")?;
    let mut app = profile.open(false)?;
    app.catalog_ready = true;
    let level = app.mc.join("Worlds/Мой клиент/Мир/level.dat");
    write_atomic(&level, b"QA world")?;
    app.reload()?;
    let id = app.model.selected_world.clone();
    assert_eq!(id, r"Мой клиент\Мир");
    let confirm = |app: &mut Controller| -> Result<()> {
        app.action(Action::RemoveWorld(id.clone()))?;
        app.action(Action::Answer {
            sequence: app.prompts[0].message.sequence,
            button: Some(0),
        })
    };
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(3)
        .open(&level)?;
    confirm(&mut app)?;
    assert_eq!(app.model.selected_world, id);
    assert_eq!(app.prompts.len(), 1);
    let warning = &app.prompts[0].message;
    assert_eq!(warning.title, "Некоторые миры не удалены");
    assert!(warning.detail.contains(&id));
    app.dismiss_sequence(warning.sequence);
    drop(lock);
    confirm(&mut app)?;
    assert!(!level.exists());
    assert!(app.prompts.is_empty() && app.model.selected_world.is_empty());
    assert_eq!(
        profile
            .open(false)?
            .settings
            .get("selectedWorldRelativePath"),
        ""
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
async fn resumed_session_keeps_live_pack_separate_from_saved_selection() -> Result<()> {
    use launch::Resumed;
    let profile = Profile::create("уже запущено")?;
    let mut app = profile.open(true)?;
    let active = "Запущенная сборка";
    let pack = app.mc.join("Packs").join(active);
    let jar = pack.join("mods/example.jar");
    write_atomic(&jar, b"version1")?;
    write_atomic(
        &pack.join("portable-pack.json"),
        br#"{"schemaVersion":1,"minecraftVersion":"1.7.10","loader":{"type":"vanilla"}}"#,
    )?;
    let previous = app.library.pack_hash(active, &app.stop)?;
    write_atomic(&jar, b"version2")?;
    let current = app.library.pack_hash(active, &app.stop)?;
    assert_ne!(previous, current);
    app.member.remove(active);
    app.settings.set_membership(&app.member)?;
    let settings = app.mc.join("Personal/settings.json");
    let before = fs::read(&settings)?;
    let game = lm_runtime::GameSession {
        process_id: 101,
        started_utc: chrono::Utc::now(),
        pack_relative_path: active.to_owned(),
        playtime_repository: None,
        component_hashes: vec![],
        component_revision: None,
    };
    let binding = Resumed::identify(std::slice::from_ref(&game));
    app.resumed = Some(binding.clone());
    app.catalog_ready = true;
    app.reload()?;
    assert_eq!(app.model.selected_pack, active);
    assert_eq!(app.member.client_relative_path, "Мой клиент");
    assert!(app.model.packs.iter().any(|p| p.id == active));
    app.generation = 4;
    let mut reused = game.clone();
    reused.started_utc += chrono::Duration::seconds(60);
    let another = Resumed::identify(std::slice::from_ref(&reused));
    let ambiguous = Resumed::identify(&[game, reused]);
    assert_eq!(ambiguous, Resumed::Unknown);
    for (generation, name, observed) in [
        (3, active, Some(binding.clone())),
        (4, "Мой клиент", Some(binding.clone())),
        (4, active, Some(another)),
        (4, active, Some(ambiguous.clone())),
        (4, active, None),
    ] {
        app.publish_checked_hash(generation, name, observed, previous.clone());
        assert!(app.wire_presence().pack_hash.is_empty());
    }
    app.publish_checked_hash(4, active, Some(binding), current.clone());
    assert_eq!(app.wire_presence().pack_hash, current);
    assert_eq!(app.wire_presence().pack_name, active);
    app.resumed = Some(ambiguous);
    app.reload()?;
    app.select_current();
    assert!(app.wire_presence().pack_hash.is_empty());
    assert!(app.wire_presence().pack_name.is_empty());
    assert!(app.model.packs.is_empty());
    assert_eq!(before, fs::read(&settings)?);
    drop(app);
    if let Some(java) = std::env::var_os("LM_RESUME_JAVA") {
        waiting_jvm(&profile, Path::new(&java), active, &current).await?;
        assert_eq!(before, fs::read(settings)?);
    }
    Ok(())
}

async fn waiting_jvm(profile: &Profile, java: &Path, active: &str, hash: &str) -> Result<()> {
    use std::process::{Child, Command, Stdio};
    struct Waiting(Child);
    impl Drop for Waiting {
        fn drop(&mut self) {
            drop(self.0.stdin.take());
            for _ in 0..50 {
                if self.0.try_wait().is_ok_and(|s| s.is_some()) {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap();
    let target = project.join("artifacts/agent-runs/rust-migration/target");
    ensure!(
        profile
            .0
            .canonicalize()?
            .starts_with(target.canonicalize()?)
    );
    ensure!(java.is_absolute() && java.ends_with("java.exe"));
    let mc = profile.0.join("Minecraft");
    let dir = mc.join("Personal/Temp/ResumeQA");
    fs::create_dir_all(&dir)?;
    write_atomic(
        &dir.join("Wait.java"),
        br#"class Wait {
            public static void main(String[] args) throws Exception {
                java.nio.file.Files.writeString(java.nio.file.Path.of("ready"), "started");
                System.in.read();
            }
        }"#,
    )?;
    let mut command = Command::new(java);
    let continuous = std::env::var("LM_RESUME_MEMORY").as_deref() == Ok("1");
    if continuous {
        command.args(["-Xms1g", "-Xmx1g", "-XX:+AlwaysPreTouch"]);
    } else {
        command.args(["-Xms8m", "-Xmx64m"]);
    }
    for key in [
        "JDK_JAVA_OPTIONS",
        "JAVA_TOOL_OPTIONS",
        "_JAVA_OPTIONS",
        "CLASSPATH",
    ] {
        command.env_remove(key);
    }
    for key in ["TEMP", "TMP", "APPDATA", "LOCALAPPDATA", "USERPROFILE"] {
        command.env(key, &dir);
    }
    let child = Waiting(
        command
            .current_dir(&dir)
            .args([
                "-XX:ActiveProcessorCount=2",
                "-XX:-UsePerfData",
                "-Djava.awt.headless=true",
                "-Duser.home=.",
                "-Djava.io.tmpdir=.",
                "Wait.java",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?,
    );
    let pid = child.0.id();
    let session =
        json!({"ProcessId":pid, "StartedUtc":chrono::Utc::now(),"PackRelativePath":active});
    write_atomic(
        &mc.join(format!("Personal/ClientSessions/{pid}.json")),
        &serde_json::to_vec(&session)?,
    )?;
    tokio::time::timeout(Duration::from_secs(15), async {
        while !dir.join("ready").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    let mut child = Some(child);
    let live = lm_runtime::live_sessions(&mc)?;
    assert_eq!(live.len(), 1);
    let (mut app, queue) = load_controller(
        &profile.0,
        &profile.0,
        &profile.0.join("background.png"),
        true,
        false,
        StartupTrace::begin(),
    )?;
    app.catalog_ready = true;
    app.reload()?;
    app.resume(live);
    // A second catalog/account refresh must not replace a live selection.
    app.reload()?;
    for running in [true, false] {
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                while let Ok(work) = queue.try_recv() {
                    work(&mut app).unwrap();
                }
                if app.model.running == running && !app.hash.is_empty() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        if running {
            assert_eq!(app.wire_presence().pack_hash, hash);
            assert_eq!(app.wire_presence().pack_name, active);
            assert_eq!(app.game_version, "1.7.10");
            if continuous {
                let mut samples = memory::Session::default();
                let start = Instant::now();
                for _ in 0..20 {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                    ensure!(
                        lm_runtime::live_sessions(&mc)?
                            .iter()
                            .any(|s| s.process_id == pid)
                    );
                    samples.sample(pid);
                }
                let minutes = (start.elapsed().as_secs() / 60) as u32;
                samples.finish(&mc, active, 1, minutes);
                let record: Value = serde_json::from_slice(&fs::read(
                    mc.join("Personal/memory-measurements.json"),
                )?)?;
                let entries = record.as_object().unwrap();
                assert_eq!(entries.len(), 1);
                let (key, row) = entries.iter().next().unwrap();
                assert!(key.starts_with(&active.to_lowercase()));
                assert_eq!(row.as_array().unwrap().len(), 1);
                assert_eq!(row[0]["minutes"], minutes);
                assert_eq!(row[0]["heapMb"], 1024);
                eprintln!(
                    "memory session from 20 samples in {:?} = {row}",
                    start.elapsed()
                );
            }
            // Close our only Windows process handle before the exit poll.
            drop(child.take());
        } else {
            assert_eq!(app.model.selected_pack, "Мой клиент");
            assert_ne!(app.wire_presence().pack_hash, hash);
            assert!(app.resumed.is_none() && !app.model.packs.iter().any(|p| p.id == active));
        }
    }
    println!("JVM resume verified, active SHA256={hash}");
    Ok(())
}

#[tokio::test]
async fn hash_difference_only_warns_when_both_hashes_are_known() -> Result<()> {
    use crate::online::log_pack_difference;
    let profile = Profile::create("отличие хешей")?;
    let mc = profile.0.join("Minecraft");
    let local = "a".repeat(64);
    let remote = "b".repeat(64);
    let path = mc.join("Personal/Logs/logs.log");
    for value in ["", "missing", "bad", &"z".repeat(64), &local.to_uppercase()] {
        log_pack_difference(&mc, &local, value);
        log_pack_difference(&mc, value, &local);
    }
    assert!(!path.exists());
    log_pack_difference(&mc, &local, &remote);
    let line = fs::read_to_string(path)?;
    assert!(line.contains("Pack hash mismatch (другая сборка)"));
    assert!(!line.contains(&local) && !line.contains(&remote));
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

#[tokio::test]
async fn cleanup_timeout_starts_only_after_presentation() -> Result<()> {
    let profile = Profile::create("уборка")?;
    let mut app = profile.open(false)?;
    app.model.maintenance = "99%".into();
    app.action(Action::MaintenancePresented)?;
    assert!(app.hide_maintenance.is_none());
    app.model.maintenance = "100%".into();
    let before = Instant::now();
    app.action(Action::MaintenancePresented)?;
    let deadline = app.hide_maintenance.unwrap();
    assert!(deadline >= before + Duration::from_millis(900));
    app.action(Action::MaintenancePresented)?;
    assert_eq!(app.hide_maintenance, Some(deadline));
    Ok(())
}

#[tokio::test]
async fn service_work_preserves_pending_frames_and_interactive_work_wakes_ui() -> Result<()> {
    let profile = Profile::create("queue-refresh")?;
    let mut app = profile.open(false)?;
    let (tx, rx) = mpsc::channel();
    let queue = Queue(tx);
    for pending in [false, true] {
        app.changed = pending;
        queue.post_service(|app| app.world_status.0.push('a'));
        rx.try_recv()?(&mut app)?;
        assert_eq!(app.changed, pending);
    }
    assert_eq!(app.world_status.0, "aa");
    app.changed = false;
    queue.post(|_| Ok(()));
    rx.try_recv()?(&mut app)?;
    assert!(app.changed);
    app.changed = false;
    queue.post(|_| bail!("expected"));
    assert!(rx.try_recv()?(&mut app).is_err());
    assert!(app.changed);
    Ok(())
}

// Optional local run with Steam closed exercises the real Steam DLL and
// live GitHub preview. Run alone: it changes TEMP/TMP for this test process.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clean_profile_only_materializes_on_explicit_disk_use() -> Result<()> {
    use base64::Engine;
    let root = std::env::current_exe()?
        .parent()
        .unwrap()
        .join(format!("Первый запуск {}", std::process::id()));
    fs::create_dir(&root)?;
    let profile = Profile(root);
    let skin = profile.0.join("Мой скин.png");
    fs::write(&skin,base64::engine::general_purpose::STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAkklEQVR4nO3QQREAAAiAMPuX1hh7yBJwzD43OkBrgA7QGqADtAboAK0BOkBrgA7QGqADtAboAK0BOkBrgA7QGqADtAboAK0BOkBrgA7QGqADtAboAK0BOkBrgA7QGqADtAboAK0BOkBrgA7QGqADtAboAK0BOkBrgA7QGqADtAboAK0BOkBrgA7QGqADtAboAO0ARtDDsqXe37wAAAAASUVORK5CYII=")?)?;
    let (mut app, queue) = open_controller(&profile.0, None, false, false, StartupTrace::begin())?;
    app.catalog_ready = true;
    app.startup = false;
    log(&app.mc, "Проверка первого запуска?secret");
    app.action(Action::SaveName("NewPlayer".into()))?;
    app.action(Action::SelectSkin(skin.clone()))?;
    app.action(Action::SetMemory(3))?;
    let id = app.catalog.packs[0].relative_path.clone();
    let smoke = std::env::var_os("LM_FIRST_PLAY_STEAM_CLOSED").is_some();
    if smoke {
        app.action(Action::ToggleMembership(id.clone()))?;
        let until = Instant::now() + Duration::from_secs(90);
        while app.model.checking_pack {
            queue.recv_timeout(until.saturating_duration_since(Instant::now()))?(&mut app)?;
            assert!(!app.mc.try_exists()?);
        }
    } else {
        app.member.add(&id);
        app.settings.set_membership(&app.member)?;
        app.reload()?;
    }
    app.tick();
    app.refresh();
    assert!(!app.model.can_play);
    app.action(Action::Play {
        editing_name: false,
    })?;
    assert!(!app.mc.exists());
    app.preview_steam(Some("Preview".into()));
    app.refresh();
    assert!(app.account.is_none() && app.model.steam_name.is_none());
    assert_eq!(app.nickname(), "NewPlayer");
    app.preview_steam(None);
    app.refresh();
    assert!(!app.model.can_play);
    app.preview_steam(Some(String::new()));
    app.refresh();
    assert!(app.model.can_play);
    app.preview_steam(Some("Other".into()));
    app.refresh();
    assert!(app.account.is_none() && !app.model.can_send_report);
    assert!(
        app.model.can_play && app.model.steam_deferred,
        "{}",
        app.model.play_hint
    );
    assert!(app.service.is_none() && app.model.placement.as_os_str().is_empty());
    assert!(!app.mc.try_exists()?);
    if smoke {
        app.action(Action::Play {
            editing_name: false,
        })?;
        assert!(!app.model.can_play || app.model.steam_preview.is_none());
        assert!(!app.mc.exists());
        // Exercise the Steamworks refusal independently of the UI precheck.
        app.connect_first_session(Some(false))?;
        assert!(app.model.preparing && app.first_play.is_some());
        let until = Instant::now() + Duration::from_secs(20);
        while app.first_play.is_some() {
            queue.recv_timeout(until.saturating_duration_since(Instant::now()))?(&mut app)?;
        }
        assert!(app.account.is_none() && !app.model.preparing && !app.model.steam_deferred);
        app.close();
        app.service.take();
    } else {
        app.persist_first_session()?;
        app.first_play = Some(false);
        app.model.preparing = true;
        app.model.play = progress("Проверка Steam", None);
        assert_eq!(app.finish_steam_check(), Some(false));
        assert_eq!(app.finish_steam_check(), None);
    }
    assert!(!app.model.play.dots && app.model.play.fraction.is_none());
    while app.tasks > 0 {
        queue.recv_timeout(Duration::from_secs(10))?(&mut app)?;
    }
    let saved = Settings::open(&app.mc)?;
    let log = fs::read_to_string(app.mc.join("Personal/Logs/logs.log"))?;
    assert!(log.contains("Проверка первого запуска") && !log.contains("secret"));
    assert_eq!(saved.get("playerName"), "NewPlayer");
    assert_eq!(saved.skin_source(&app.mc), skin);
    assert_eq!(saved.data["maxMemoryGb"], 3.min(app.model.max_memory_gb));
    assert_eq!(saved.membership()?.client_relative_path, id);
    assert!(saved.membership()?.contains(&id));
    assert!(app.prepared.as_ref().unwrap().steam_dll.is_file());
    assert!(
        app.model
            .placement
            .ends_with("Personal/window-placement.json")
    );
    assert!(!app.pending_install);
    app.model.steam_deferred = false;
    assert!(app.resume_first_play(false).is_err());
    assert!(!app.model.can_play && !app.model.running && !app.model.preparing);
    assert!(!app.mc.join("Packs").exists());
    Ok(())
}
