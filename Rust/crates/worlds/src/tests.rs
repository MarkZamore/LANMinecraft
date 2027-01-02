use super::*;
use nbt::{Compound, Nbt, Tag};
use std::ops::Deref;
use uuid::Uuid;
mod model_reset;

pub(crate) struct Sandbox(PathBuf);
impl Sandbox {
    pub(crate) fn new() -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap()
            .join("artifacts/agent-runs/rust-migration/worlds")
            .join(format!("Тест миров {}", Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Deref for Sandbox {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap()
            .join("artifacts/agent-runs/rust-migration/worlds");
        assert_eq!(self.parent(), Some(root.as_path()));
        for game in ["game", "игра", "game2"] {
            let link = self.join(game).join("saves");
            if fs::symlink_metadata(&link).is_ok_and(|m| is_link(&m)) {
                #[cfg(windows)]
                fs::remove_dir(link).unwrap();
                #[cfg(not(windows))]
                fs::remove_file(link).unwrap();
            }
        }
        remove_tree(&root, self).unwrap()
    }
}
pub(crate) fn ctx(n: u64, version: &str) -> WorldContext {
    WorldContext {
        build_name: "Сборка".into(),
        build_relative_path: "Pack".into(),
        pack_hash: "hash".into(),
        minecraft_version: version.into(),
        steam_id: SteamId::new(76561198000000000 + n).unwrap(),
        identity_name: format!("Player{n}"),
    }
}
pub(crate) fn world(root: &Path, context: &WorldContext, name: &str) -> PathBuf {
    let path = for_build(root, "Pack").unwrap().join(name);
    fs::create_dir_all(&path).unwrap();
    let mut meta = WorldMetadata {
        build_relative_path: "Pack".into(),
        build_name: "Сборка".into(),
        ..Default::default()
    };
    meta.bind(context, false);
    meta.record_platform(&context.minecraft_version).unwrap();
    let mut level = Nbt::default();
    let data = level.root.ensure_group("Data").unwrap();
    let mut player = Compound::default();
    player.set("XpLevel", Tag::Value(3, 17i32.to_be_bytes().to_vec()));
    let id = Uuid::parse_str(&context.minecraft_uuid()).unwrap();
    match PlayerStorage::for_minecraft(&context.minecraft_version) {
        PlayerStorage::Standard => {
            data.ensure_group("WorldGenSettings").unwrap();
            player.set("UUID", Tag::uuid(id));
            data.set("Player", Tag::Group(player));
        }
        PlayerStorage::Nested => {
            data.set("singleplayer_uuid", Tag::uuid(id));
            let mut settings = Nbt::default();
            settings.root.ensure_group("data").unwrap();
            atomic(
                &path.join("data/minecraft/world_gen_settings.dat"),
                &settings.encode().unwrap(),
            )
            .unwrap();
            player.set("UUID", Tag::uuid(id));
            atomic(
                &path.join(format!("players/data/{id}.dat")),
                &Nbt {
                    name: Vec::new(),
                    root: player,
                }
                .encode()
                .unwrap(),
            )
            .unwrap();
        }
        PlayerStorage::Legacy => {
            meta.legacy_host_steam_id64 = context.steam_id.to_string();
            data.set("Player", Tag::Group(player));
        }
    }
    json(&path.join(METADATA), &meta).unwrap();
    atomic(&path.join("level.dat"), &level.encode().unwrap()).unwrap();
    path
}
#[test]
fn java_modified_utf8_preserves_supplementary_text_and_nul() {
    let expected = b"\xed\xa0\xbd\xed\xb8\x80\xc0\x80";
    assert_eq!(nbt::java_string("😀\0".as_bytes()).unwrap(), expected);
    assert_eq!(nbt::java_string(expected).unwrap(), expected);
    assert_eq!(
        nbt::java_string("мир".as_bytes()).unwrap(),
        "мир".as_bytes()
    );
    assert!(nbt::java_string(&[0xe1]).is_err());
}
#[test]
fn hostile_lengths_never_allocate_declared_size() {
    for id in [7, 9, 11, 12] {
        let mut bytes = vec![10, 0, 0, id, 0, 0];
        if id == 9 {
            bytes.push(1)
        }
        bytes.extend(i32::MAX.to_be_bytes());
        assert!(Nbt::decode(&bytes).is_err())
    }
}
#[test]
fn nbt_round_trip_legacy_uuid_and_custom_fields() {
    let mut file = Nbt::default();
    let uuid = Uuid::new_v4();
    file.root
        .set("UUIDMost", Tag::Value(4, uuid.as_bytes()[..8].to_vec()));
    file.root
        .set("UUIDLeast", Tag::Value(4, uuid.as_bytes()[8..].to_vec()));
    file.root.set(
        "unknown",
        Tag::Value(9, vec![10, 0, 0, 0, 1, 3, 0, 1, b'x', 8, 7, 6, 5, 0]),
    );
    assert_eq!(file.root.uuid().unwrap(), uuid);
    assert_eq!(Nbt::decode(&file.encode().unwrap()).unwrap(), file)
}
#[test]
fn list_is_not_a_claim_and_keeps_owner_across_accounts() {
    let root = Sandbox::new();
    let p = root.join("Worlds/Новый мир");
    fs::create_dir_all(&p).unwrap();
    fs::write(p.join("level.dat"), []).unwrap();
    let a = ctx(1, "1.20.1");
    let b = ctx(2, "1.20.1");
    assert_eq!(
        list_worlds(&root, None).unwrap()[0].display_name(),
        "Новый мир (неизвестно)"
    );
    assert!(!p.join(METADATA).exists());
    list_worlds(&root, Some(&a)).unwrap();
    list_worlds(&root, Some(&b)).unwrap();
    let m = read_metadata(&p).unwrap().unwrap();
    assert_eq!(m.owner_identity_id, a.minecraft_uuid());
    assert_eq!(m.current_holder_identity_id, b.minecraft_uuid());
    assert!(m.build_relative_path.is_empty());
    saves::prepare(&root, &root.join("game"), "Pack").unwrap();
    assert!(p.exists());
    assert!(!root.join("game/saves/Новый мир").exists())
}
#[test]
fn switch_junction_and_adopt_same_names_without_overwrite() {
    let root = Sandbox::new();
    let game = root.join("игра");
    world(&root, &ctx(1, "1.20.1"), "Новый мир");
    let old = game.join("saves/Новый мир");
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("level.dat"), b"mine").unwrap();
    saves::prepare(&root, &game, "Pack").unwrap();
    assert_eq!(
        fs::read(game.join("saves/Новый мир (1)/level.dat")).unwrap(),
        b"mine"
    );
    assert!(!is_link(
        &fs::symlink_metadata(game.join("saves/Новый мир")).unwrap()
    ));
    saves::prepare(&root, &game, "Pack").unwrap();
    saves::prepare(&root, &game, "Other").unwrap();
    assert!(!game.join("saves/Новый мир (1)").exists());
    assert_eq!(list_worlds(&root, None).unwrap().len(), 2)
}

struct ListingJunction(PathBuf);
impl ListingJunction {
    fn new(link: PathBuf, target: &Path) -> Self {
        saves::create_junction(&link, target).unwrap();
        Self(link)
    }
}
impl Drop for ListingJunction {
    fn drop(&mut self) {
        #[cfg(windows)]
        fs::remove_dir(&self.0).unwrap();
        #[cfg(not(windows))]
        fs::remove_file(&self.0).unwrap();
    }
}

#[test]
fn listing_isolates_bad_level_without_weakening_destructive_scans() {
    let root = Sandbox::new();
    let c = ctx(1, "1.20.1");
    let good = world(&root, &c, "Сосед");
    let before = fs::read(good.join("level.dat")).unwrap();
    let flat = root.join("Worlds/Старый мир");
    let broken = root.join("Worlds/Pack/Ошибка");
    let outside = root.join("Другая папка");
    for path in [&flat, &outside, &broken] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(flat.join("level.dat"), b"flat").unwrap();
    fs::write(outside.join("level.dat"), b"outside").unwrap();
    let _bad = ListingJunction::new(broken.join("level.dat"), &outside);
    let _alias = ListingJunction::new(root.join("Worlds/Ссылка"), &outside);
    for context in [None, Some(&c)] {
        let rows = list_worlds(&root, context).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().any(|row| row.path == good));
        assert!(rows.iter().any(|row| row.path == flat));
    }
    assert!(!broken.join(METADATA).exists());
    assert!(!outside.join(METADATA).exists());
    // Migration, preparation, removal and transfer still use strict checks.
    assert!(saves::world(&broken).is_err());
    assert!(saves::enumerate(&root).is_err());
    assert!(saves::direct_worlds(&root.join("Worlds/Pack")).is_err());
    assert!(RemovalPlan::new(&root, None).is_err());
    assert!(RemovalPlan::new(&root, Some(&broken)).is_err());
    assert!(prepare_launch(&root, &root.join("game"), &c).is_err());
    assert_eq!(fs::read(good.join("level.dat")).unwrap(), before);
    assert_eq!(fs::read(outside.join("level.dat")).unwrap(), b"outside");
}

#[test]
fn listing_rejects_a_linked_world_root_and_isolates_a_broken_flat_world() {
    let root = Sandbox::new();
    let c = ctx(1, "1.20.1");
    let outside = root.join("Другая папка");
    fs::create_dir_all(outside.join("Скрытый мир")).unwrap();
    fs::write(outside.join("Скрытый мир/level.dat"), b"outside").unwrap();
    assert!(list_worlds(&root, Some(&c)).unwrap().is_empty());
    {
        let _link = ListingJunction::new(root.join("Worlds"), &outside);
        assert!(list_worlds(&root, Some(&c)).is_err());
        assert!(!outside.join("Скрытый мир").join(METADATA).exists());
    }
    let good = world(&root, &c, "Корректный");
    let bad = root.join("Worlds/Старый");
    fs::create_dir_all(bad.join("Вложенная папка")).unwrap();
    fs::write(bad.join("Вложенная папка/level.dat"), b"not a pack").unwrap();
    let _level = ListingJunction::new(bad.join("level.dat"), &outside);
    let rows = list_worlds(&root, Some(&c)).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, good);
    assert!(!bad.join("Вложенная папка").join(METADATA).exists());
    assert!(saves::enumerate(&root).is_err());
}
#[test]
fn all_formats_change_accounts_and_restore_the_original_character() {
    for version in ["1.6.4", "1.20.1", "26.1", "26.2", "26.3"] {
        let root = Sandbox::new();
        let a = ctx(1, version);
        let b = ctx(2, version);
        let p = world(&root, &a, "World");
        let original = Nbt::read(&p.join("level.dat")).unwrap();
        let game = root.join("game");
        fs::write(p.join("level.dat_old"), b"preserved").unwrap();
        for c in [&a, &a, &b, &a] {
            prepare_launch(&root, &game, c).unwrap();
            validate_manifest(&p).unwrap();
            if c.steam_id == a.steam_id {
                assert_eq!(Nbt::read(&p.join("level.dat")).unwrap(), original)
            } else {
                let file = Nbt::read(&p.join("level.dat")).unwrap();
                let data = file.root.group("Data").unwrap().unwrap();
                assert!(data.get("Player").is_none() && data.get("singleplayer_uuid").is_none());
            }
            assert_eq!(fs::read(p.join("level.dat_old")).unwrap(), b"preserved")
        }
    }
}
#[test]
fn legacy_unassigned_player_never_belongs_to_recipient() {
    let root = Sandbox::new();
    let a = ctx(1, "1.6.4");
    let p = world(&root, &a, "Old");
    let mut m = read_metadata(&p).unwrap().unwrap();
    m.legacy_host_steam_id64.clear();
    json(&p.join(METADATA), &m).unwrap();
    let named = p.join("players/OldNick.dat");
    let unknown = Nbt::default().encode().unwrap();
    atomic(&named, &unknown).unwrap();
    prepare_launch(&root, &root.join("game"), &a).unwrap();
    let files = children(&p.join("players")).unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(fs::read(named).unwrap(), unknown);
    assert!(
        files
            .iter()
            .any(|file| filename(file).unwrap().starts_with("unassigned-"))
    );
    assert!(!p.join("playerdata").exists());
    let manifest: serde_json::Value = read_json(&p.join(PLAYERS)).unwrap();
    assert_eq!(manifest["unassignedFiles"].as_array().unwrap().len(), 2);
    assert!(manifest["players"].as_array().unwrap().is_empty());
}
#[test]
fn nested_old_only_and_corrupt_primary() {
    let root = Sandbox::new();
    let a = ctx(1, "26.2");
    let p = world(&root, &a, "world");
    let file = p.join(format!("players/data/{}.dat", a.minecraft_uuid()));
    let old = file.with_extension("dat_old");
    fs::rename(&file, &old).unwrap();
    prepare_launch(&root, &root.join("game"), &a).unwrap();
    assert!(!file.exists());
    assert_eq!(
        read_level_player_uuid(&p).unwrap().unwrap().to_string(),
        a.minecraft_uuid()
    );
    fs::write(&file, b"damaged").unwrap();
    let before = fs::read(p.join("level.dat")).unwrap();
    assert!(prepare_launch(&root, &root.join("game"), &a).is_err());
    assert_eq!(fs::read(p.join("level.dat")).unwrap(), before)
}
#[test]
fn different_platform_and_linked_profiles_cannot_be_prepared() {
    let root = Sandbox::new();
    let c = ctx(1, "26.3");
    let p = world(&root, &c, "world");
    let game = root.join("game");
    assert!(prepare_launch(&root, &game, &ctx(1, "1.6.4")).is_err());
    let d = p.join("players/stats");
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    saves::create_junction(&d, &outside).unwrap();
    let result = prepare_launch(&root, &game, &c);
    #[cfg(windows)]
    fs::remove_dir(d).unwrap();
    #[cfg(not(windows))]
    fs::remove_file(d).unwrap();
    assert!(result.is_err())
}
#[test]
fn unreadable_schema_is_never_replaced() {
    let root = Sandbox::new();
    let c = ctx(1, "1.20.1");
    let p = world(&root, &c, "world");
    let future = br#"{"schemaVersion":99}"#;
    fs::write(p.join(METADATA), future).unwrap();
    assert!(read_metadata(&p).is_err_and(|error| error.to_string().contains("Обновите лаунчер")));
    list_worlds(&root, Some(&c)).unwrap();
    assert!(prepare_launch(&root, &root.join("game"), &c).is_err());
    assert_eq!(fs::read(p.join(METADATA)).unwrap(), future)
}
#[test]
fn stamp_only_session_lock_written_by_launch_account() {
    let root = Sandbox::new();
    let a = ctx(1, "1.6.4");
    let s = prepare_launch(&root, &root.join("game"), &a).unwrap();
    for n in ["played", "other"] {
        let p = world(&root, &a, n);
        fs::remove_file(p.join(METADATA)).unwrap();
        if n == "played" {
            std::thread::sleep(std::time::Duration::from_millis(20));
            fs::write(p.join("session.lock"), [42]).unwrap()
        }
    }
    assert_eq!(s.stamp_closed().unwrap(), vec!["played"]);
    assert_eq!(
        read_metadata(&root.join("Worlds/Pack/played"))
            .unwrap()
            .unwrap()
            .legacy_host_steam_id64,
        a.steam_id.to_string()
    );
    assert!(!root.join("Worlds/Pack/other").join(METADATA).exists())
}
#[test]
fn undo_on_drop_restores_backup_and_removes_only_new_profile() {
    let root = Sandbox::new();
    let a = ctx(1, "1.20.1");
    let p = world(&root, &a, "A");
    let level = p.join("level.dat");
    let before = fs::read(&level).unwrap();
    let player = p.join("playerdata/new.dat");
    {
        let mut tx = transaction::Tx::new(&root, "test").unwrap();
        tx.write(&level, b"broken").unwrap();
        tx.write(&player, b"new").unwrap();
    }
    assert_eq!(fs::read(&level).unwrap(), before);
    assert!(!player.exists());
}
#[test]
fn csharp_recovery_respects_pid_age_and_version() {
    for mode in ["active", "future", "old", "live", "committed", "damaged"] {
        let root = Sandbox::new();
        let c = ctx(1, "1.20.1");
        let p = world(&root, &c, "world");
        let level = p.join("level.dat");
        let dir = root
            .join("Personal/ProfileTransactions")
            .join(Uuid::new_v4().simple().to_string());
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("000000.backup"), b"prior").unwrap();
        let mut value = serde_json::json!({"schemaVersion":2,"operation":"old","state":"Active","createdAtUtc":now(),"ownerProcessId":0,"ownerProcessStartedAtUtc":"0001-01-01T00:00:00","entries":[{"path":level,"existed":true,"backupFile":"000000.backup","lastWriteUtc":now(),"attributes":128}]});
        match mode {
            "old" => value["createdAtUtc"] = "2020-01-01T00:00:00Z".into(),
            "live" => value["ownerProcessId"] = std::process::id().into(),
            "future" => value["schemaVersion"] = 99.into(),
            "committed" => value["state"] = "Committed".into(),
            _ => {}
        }
        json(&dir.join("transaction.json"), &value).unwrap();
        if mode == "damaged" {
            fs::write(dir.join("transaction.json"), b"{").unwrap()
        }
        recover(&root).unwrap();
        assert_eq!(dir.exists(), matches!(mode, "live" | "future"));
        assert_eq!(fs::read(level).unwrap() == b"prior", mode == "active");
        assert_eq!(
            dir.parent().unwrap().join("Quarantine").is_dir(),
            matches!(mode, "old" | "damaged")
        )
    }
}
#[test]
fn removal_rechecks_upon_confirmation_and_respects_open_lock() {
    let root = Sandbox::new();
    let a = ctx(1, "1.20.1");
    let p = world(&root, &a, "one");
    let before = RemovalPlan::new(&root, None).unwrap();
    world(&root, &a, "two");
    assert!(before.remove().is_err());
    let plan = RemovalPlan::new(&root, Some(&p)).unwrap();
    fs::write(p.join("session.lock"), [42]).unwrap();
    let lease = lock_closed(&p).unwrap();
    assert!(plan.remove().is_err());
    drop(lease);
    assert!(plan.remove().unwrap().is_empty());
    assert!(!p.exists());
    assert_eq!(list_worlds(&root, None).unwrap().len(), 1)
}

#[cfg(windows)]
#[test]
fn removal_preserves_entire_world_when_a_descendant_denies_delete() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };

    let root = Sandbox::new();
    let context = ctx(1, "1.20.1");
    let blocked = world(&root, &context, "Мир с занятым регионом");
    let other = world(&root, &context, "Свободный");
    atomic(&blocked.join("session.lock"), b"closed").unwrap();
    atomic(&blocked.join("data/map_0.dat"), b"map").unwrap();
    let region = blocked.join("region/r.0.0.mca");
    atomic(&region, b"chunks").unwrap();
    let before = [
        "level.dat",
        METADATA,
        "session.lock",
        "data/map_0.dat",
        "region/r.0.0.mca",
    ]
    .map(|p| (p, fs::read(blocked.join(p)).unwrap()));
    for target in [region, blocked.join("region")] {
        let plan = RemovalPlan::new(&root, None).unwrap();
        let held = fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(target)
            .unwrap();
        assert_eq!(plan.remove().unwrap(), vec![blocked.clone()]);
        assert!(!other.exists());
        for (path, bytes) in &before {
            assert_eq!(&fs::read(blocked.join(path)).unwrap(), bytes);
        }
        drop(held);
    }
    let retry = RemovalPlan::new(&root, Some(&blocked)).unwrap();
    assert!(retry.remove().unwrap().is_empty());
    assert!(!blocked.exists());
}

#[cfg(windows)]
#[test]
fn removal_skips_a_world_with_a_nested_junction() {
    let root = Sandbox::new();
    let p = world(&root, &ctx(1, "1.20.1"), "Мир");
    let outside = root.join("Другая папка");
    atomic(&outside.join("file"), b"unrelated").unwrap();
    atomic(&p.join("region/r.1.1.mca"), b"chunks").unwrap();
    let level = fs::read(p.join("level.dat")).unwrap();
    let plan = RemovalPlan::for_build(&root, "Pack").unwrap();
    let link = ListingJunction::new(p.join("region/linked"), &outside);
    assert_eq!(plan.remove().unwrap(), vec![p.clone()]);
    assert_eq!(fs::read(p.join("level.dat")).unwrap(), level);
    assert_eq!(fs::read(p.join("region/r.1.1.mca")).unwrap(), b"chunks");
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"unrelated");
    assert_eq!(
        fs::canonicalize(&link.0).unwrap(),
        fs::canonicalize(&outside).unwrap()
    );
    drop(link);
    assert!(plan.remove().unwrap().is_empty());
    assert_eq!(fs::read(outside.join("file")).unwrap(), b"unrelated");
}

#[test]
fn migrate_flat_and_adopt_locked_saves_and_orphan_shells() {
    let root = Sandbox::new();
    let c = ctx(1, "1.20.1");
    let game = root.join("game");
    let p = world(&root, &c, "A");
    let flat = root.join("Worlds/A");
    atomic(&p.join("session.lock"), b"closed").unwrap();
    rename_new(&p, &flat).unwrap();
    let existing = game.join("saves/B");
    fs::create_dir_all(&existing).unwrap();
    atomic(&existing.join("level.dat"), b"from instance").unwrap();
    atomic(&existing.join("session.lock"), b"closed").unwrap();
    let lease = lock_closed(&existing).unwrap();
    assert!(saves::prepare(&root, &game, "Pack").is_err());
    assert!(world_exists(&existing));
    assert!(world_exists(&p));
    assert!(!flat.exists());
    drop(lease);
    saves::prepare(&root, &game, "Pack").unwrap();
    let build = root.join("Worlds/Pack");
    assert!(world_exists(&build.join("B")));
    let shell = build.join("deleted");
    fs::create_dir_all(shell.join("region/child")).unwrap();
    fs::create_dir_all(p.join("datapacks/empty")).unwrap();
    atomic(&p.join("EnderStorage/known"), b"keep").unwrap();
    atomic(&build.join("unknown/data"), b"keep").unwrap();
    saves::cleanup_placeholders(&root).unwrap();
    assert!(!shell.exists());
    assert!(!p.join("datapacks").exists());
    assert!(p.join("EnderStorage/known").is_file());
    assert!(build.join("unknown/data").is_file());
}
fn world_exists(path: &Path) -> bool {
    path.join("level.dat").is_file()
}

#[test]
fn saves_preserves_unknown_files_and_relinks_after_portable_move() {
    let root = Sandbox::new();
    let game = root.join("game");
    atomic(&game.join("saves/other.txt"), b"keep").unwrap();
    saves::prepare(&root, &game, "Pack").unwrap();
    assert_eq!(fs::read(game.join("saves/other.txt")).unwrap(), b"keep");
    assert!(!is_link(&fs::symlink_metadata(game.join("saves")).unwrap()));
    let game2 = root.join("game2");
    fs::create_dir_all(&game2).unwrap();
    let previous = root.join("old");
    fs::create_dir_all(&previous).unwrap();
    saves::create_junction(&game2.join("saves"), &previous).unwrap();
    fs::remove_dir(&previous).unwrap();
    saves::prepare(&root, &game2, "Pack").unwrap();
    assert_eq!(
        fs::canonicalize(game2.join("saves")).unwrap(),
        fs::canonicalize(root.join("Worlds/Pack")).unwrap()
    )
}
#[test]
fn generation_settings_restored_only_from_a_valid_donor() {
    for donor in [Some("level.dat_old"), Some(nbt::BACKUP), None] {
        let root = Sandbox::new();
        let c = ctx(1, "1.20.1");
        let p = world(&root, &c, "A");
        let level = p.join("level.dat");
        let original = fs::read(&level).unwrap();
        let mut broken = Nbt::decode(&original).unwrap();
        broken
            .root
            .ensure_group("Data")
            .unwrap()
            .remove("WorldGenSettings");
        let damaged = broken.encode().unwrap();
        atomic(&level, &damaged).unwrap();
        if let Some(name) = donor {
            atomic(&p.join(name), &original).unwrap()
        }
        prepare_launch(&root, &root.join("game"), &c).unwrap();
        if donor.is_some() {
            let restored = Nbt::read(&level).unwrap();
            let reference = Nbt::decode(&original).unwrap();
            // 558 appends the recovered setting to the compound. The position
            // of the missing tag is not present in the damaged level.
            for key in ["WorldGenSettings", "Player"] {
                assert_eq!(
                    restored.root.group("Data").unwrap().unwrap().get(key),
                    reference.root.group("Data").unwrap().unwrap().get(key)
                )
            }
            assert_eq!(fs::read(p.join(nbt::BACKUP)).unwrap(), damaged);
            if donor == Some("level.dat_old") {
                assert_eq!(fs::read(p.join("level.dat_old")).unwrap(), original)
            }
        } else {
            assert_eq!(fs::read(&level).unwrap(), damaged);
            assert!(!p.join(nbt::BACKUP).exists());
            assert!(!p.join(PLAYERS).exists());
        }
    }
}

#[test]
fn failed_last_world_rolls_back_pointer_profiles_and_backup_of_first() {
    let root = Sandbox::new();
    let a = ctx(1, "26.2");
    let b = ctx(2, "26.2");
    let first = world(&root, &a, "A");
    let last = world(&root, &a, "Z");
    let prior = fs::read(first.join("level.dat")).unwrap();
    atomic(&first.join(nbt::BACKUP), b"before").unwrap();
    let profile = last.join(format!("players/data/{}.dat", a.minecraft_uuid()));
    fs::rename(
        &profile,
        profile.with_file_name(format!("{}.dat", Uuid::new_v4())),
    )
    .unwrap();
    assert!(prepare_launch(&root, &root.join("game"), &b).is_err());
    assert_eq!(fs::read(first.join("level.dat")).unwrap(), prior);
    assert_eq!(fs::read(first.join(nbt::BACKUP)).unwrap(), b"before");
    assert!(!first.join(PLAYERS).exists());
    assert!(!last.join(PLAYERS).exists());
    assert!(
        children(&root.join("Personal/ProfileTransactions"))
            .unwrap()
            .is_empty()
    )
}
#[test]
fn platform_snapshot_requires_pack_evidence_for_unstamped_legacy() {
    let root = Sandbox::new();
    let c = ctx(1, "1.6.4");
    let p = world(&root, &c, "A");
    let mut m = WorldMetadata::default();
    profiles::record_pack_platform(&root, &p, &mut m).unwrap();
    assert_eq!(m.player_storage, "");
    atomic(
        &root.join("Packs/Pack/portable-pack.json"),
        br#"{"minecraftVersion":"1.6.4"}"#,
    )
    .unwrap();
    profiles::record_pack_platform(&root, &p, &mut m).unwrap();
    assert_eq!(m.player_storage, "legacy-name-v1");
}
#[test]
fn metadata_correction_never_claims_an_unplayed_world_and_keeps_custom_fields() {
    let root = Sandbox::new();
    let c = ctx(1, "26.3");
    let p = world(&root, &c, "A");
    let file = p.join(METADATA);
    let mut data: serde_json::Value = read_json(&file).unwrap();
    data["playerStorage"] = "uuid-v1".into();
    data["buildRelativePath"] = "".into();
    data["custom"] = serde_json::json!({"nested":[1,2,3]});
    json(&file, &data).unwrap();
    let session = prepare_launch(&root, &root.join("game"), &c).unwrap();
    assert!(session.stamp_closed().unwrap().is_empty());
    let metadata = read_metadata(&p).unwrap().unwrap();
    assert_eq!(metadata.player_storage, "nested-uuid-v1");
    assert_eq!(metadata.build_relative_path, "");
    assert_eq!(metadata.extra["custom"], data["custom"]);
}
#[test]
fn token_for_model_reset_is_used_once_and_keeps_existing_skin() {
    let root = Sandbox::new();
    let c = ctx(1, "1.20.1");
    let p = world(&root, &c, "A");
    let game = root.join("game");
    let level = p.join("level.dat");
    let token = root.join("Packs/Pack/launcher/player-model-reset.txt");
    let edit = |disabled: u8| {
        let mut n = Nbt::read(&level).unwrap();
        let model = n
            .root
            .ensure_group("Data")
            .unwrap()
            .ensure_group("Player")
            .unwrap()
            .ensure_group("neoforge:attachments")
            .unwrap()
            .ensure_group("yes_steve_model:model_id")
            .unwrap();
        model.set("model_id", Tag::Value(8, b"\0\x05horse".to_vec()));
        model.set("disabled", Tag::Value(1, vec![disabled]));
        atomic(&level, &n.encode().unwrap()).unwrap()
    };
    edit(0);
    atomic(&token, b"first").unwrap();
    for expected in [1, 0, 1] {
        prepare_launch(&root, &game, &c).unwrap();
        let n = Nbt::read(&level).unwrap();
        let player = n
            .root
            .group("Data")
            .unwrap()
            .unwrap()
            .group("Player")
            .unwrap()
            .unwrap();
        let model = player
            .group("neoforge:attachments")
            .unwrap()
            .unwrap()
            .group("yes_steve_model:model_id")
            .unwrap()
            .unwrap();
        assert_eq!(
            model.get("model_id"),
            Some(&Tag::Value(8, b"\0\x05horse".to_vec()))
        );
        assert_eq!(model.get("disabled"), Some(&Tag::Value(1, vec![expected])));
        assert!(player.get("XpLevel").is_some());
        if expected == 1 {
            edit(0)
        } else {
            atomic(&token, b"second").unwrap()
        }
    }
}
#[test]
fn legacy_manifest_rejects_cross_account_stats_and_changed_files() {
    let root = Sandbox::new();
    let c = ctx(1, "1.6.4");
    let d = ctx(2, "1.6.4");
    let p = world(&root, &c, "A");
    let game = root.join("game");
    let stats = p.join(format!(
        "stats/stats_{}_stat.dat",
        lm_steam::legacy_name(c.steam_id)
    ));
    atomic(&stats, b"stat").unwrap();
    prepare_launch(&root, &game, &c).unwrap();
    let file = p.join(PLAYERS);
    let prior: serde_json::Value = read_json(&file).unwrap();
    let mut data = prior.clone();
    data["players"][0]["steamId64"] = d.steam_id.to_string().into();
    json(&file, &data).unwrap();
    assert!(validate_manifest(&p).is_err());
    data = prior.clone();
    data["players"][0]["files"][0]["path"] = format!(
        "stats/{}./../players/other.dat",
        lm_steam::legacy_name(c.steam_id)
    )
    .into();
    json(&file, &data).unwrap();
    assert!(validate_manifest(&p).is_err());
    json(&file, &prior).unwrap();
    atomic(&stats, b"STAt").unwrap();
    assert!(validate_manifest(&p).is_err());
}

#[test]
fn restart_after_abrupt_process_exit_and_portable_move() {
    const SIGNAL: &str = "LM_WORLD_TEST_CRASH_CHILD";
    let c = ctx(1, "1.20.1");
    if let Some(folder) = std::env::var_os(SIGNAL) {
        let sandbox = PathBuf::from(folder);
        let allowed = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap()
            .join("artifacts/agent-runs/rust-migration/worlds");
        assert_eq!(sandbox.parent(), Some(allowed.as_path()));
        guard(&allowed, &sandbox).unwrap();
        assert!(
            filename(&sandbox)
                .unwrap()
                .strip_prefix("Тест миров ")
                .is_some_and(|s| Uuid::parse_str(s).is_ok())
        );
        let root = sandbox.join("current");
        fs::create_dir(&root).unwrap();
        let p = world(&root, &c, "A");
        let mut tx = transaction::Tx::new(&root, "abrupt exit").unwrap();
        tx.write(&p.join("level.dat"), b"partial").unwrap();
        tx.write(&p.join("playerdata/new.dat"), b"incomplete")
            .unwrap();
        std::process::exit(77);
    }
    let root = Sandbox::new();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg("tests::restart_after_abrupt_process_exit_and_portable_move")
        .env(SIGNAL, root.as_os_str())
        .output()
        .unwrap();
    assert_eq!(
        result.status.code(),
        Some(77),
        "{}",
        String::from_utf8_lossy(&result.stdout)
    );
    let next = root.join("перенос");
    rename_new(&root.join("current"), &next).unwrap();
    let p = next.join("Worlds/Pack/A");
    assert_eq!(fs::read(p.join("level.dat")).unwrap(), b"partial");
    atomic(&p.join("session.lock"), b"in use").unwrap();
    let lock = lock_closed(&p).unwrap();
    assert_eq!(
        recover(&next).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    drop(lock);
    recover(&next).unwrap();
    assert_eq!(
        read_level_player_uuid(&p).unwrap().unwrap().to_string(),
        c.minecraft_uuid()
    );
    assert!(!p.join("playerdata/new.dat").exists());
    assert!(!root.join("current").exists());
    recover(&next).unwrap();
}

#[test]
fn legacy_unassigned_manifest_paths_are_exact_and_tampering_is_rejected() {
    let root = Sandbox::new();
    let owner = ctx(1, "1.6.4");
    let p = world(&root, &owner, "Мир");
    let stats = p.join("stats/OldNick.json");
    atomic(&stats, b"123").unwrap();
    prepare_launch(&root, &root.join("game"), &owner).unwrap();
    let manifest = p.join(PLAYERS);
    let original: serde_json::Value = read_json(&manifest).unwrap();
    let mut data = original.clone();
    let entries = data["unassignedFiles"].as_array_mut().unwrap();
    let index = entries
        .iter()
        .position(|f| f["path"] == "stats/OldNick.json")
        .unwrap();
    for alias in [
        "stats/../stats/OldNick.json",
        "stats/./OldNick.json",
        "stats//OldNick.json",
        r"stats\OldNick.json",
        "stats/OldNick.json.",
    ] {
        data["unassignedFiles"][index]["path"] = alias.into();
        json(&manifest, &data).unwrap();
        assert!(validate_manifest(&p).is_err(), "{alias}");
        assert_eq!(fs::read(&stats).unwrap(), b"123");
    }
    json(&manifest, &original).unwrap();
    validate_manifest(&p).unwrap();
    atomic(&stats, b"124").unwrap();
    assert!(validate_manifest(&p).is_err());
}

#[test]
fn legacy_profile_links_never_expose_external_data() {
    for name in ["players", "stats"] {
        let root = Sandbox::new();
        let owner = ctx(1, "1.6.4");
        let p = world(&root, &owner, "Old");
        let before = hash(&p.join("level.dat")).unwrap();
        let outside = root.join("outside");
        atomic(&outside.join("personal.dat"), b"sentinel").unwrap();
        let link = p.join(name);
        saves::create_junction(&link, &outside).unwrap();
        let result = prepare_launch(&root, &root.join("game"), &owner);
        #[cfg(windows)]
        fs::remove_dir(link).unwrap();
        #[cfg(not(windows))]
        fs::remove_file(link).unwrap();
        assert!(result.is_err());
        assert_eq!(hash(&p.join("level.dat")).unwrap(), before);
        assert_eq!(fs::read(outside.join("personal.dat")).unwrap(), b"sentinel");
        assert_eq!(children(&outside).unwrap().len(), 1);
        assert!(!p.join(PLAYERS).exists());
    }
}

#[test]
fn nested_handover_preserves_stats_and_requires_unlocked_complete_world() {
    let root = Sandbox::new();
    let a = ctx(1, "26.3");
    let b = ctx(2, "26.3");
    let p = world(&root, &a, "Nested");
    let game = root.join("game");
    let stats = p.join(format!("players/stats/{}.json", a.minecraft_uuid()));
    let original = fs::read(p.join("level.dat")).unwrap();
    let generation = p.join("data/minecraft/world_gen_settings.dat");
    let backup = p.join(nbt::BACKUP);
    atomic(&stats, b"123").unwrap();
    atomic(&backup, b"keep").unwrap();
    let donor = fs::read(&generation).unwrap();
    fs::remove_file(&generation).unwrap();
    assert!(prepare_launch(&root, &game, &b).is_err());
    assert_eq!(fs::read(&backup).unwrap(), b"keep");
    atomic(&generation, &donor).unwrap();
    atomic(&p.join("session.lock"), b"busy").unwrap();
    let lock = lock_closed(&p).unwrap().unwrap();
    assert!(prepare_launch(&root, &game, &b).is_err());
    drop(lock);
    assert_eq!(fs::read(p.join("level.dat")).unwrap(), original);
    assert_eq!(fs::read(&backup).unwrap(), b"keep");
    prepare_launch(&root, &game, &b).unwrap();
    validate_manifest(&p).unwrap();
    assert_eq!(fs::read(&stats).unwrap(), b"123");
    assert_eq!(fs::read(&generation).unwrap(), donor);
    let manifest = p.join(PLAYERS);
    let original: serde_json::Value = read_json(&manifest).unwrap();
    let canonical = format!("players/stats/{}.json", a.minecraft_uuid());
    let mut data = original.clone();
    let entry = data["players"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .flat_map(|player| player["files"].as_array_mut().unwrap())
        .find(|f| f["path"] == canonical)
        .unwrap();
    entry["path"] = canonical.replace("players/", "players/./").into();
    json(&manifest, &data).unwrap();
    assert!(validate_manifest(&p).is_err());
    json(&manifest, &original).unwrap();
    atomic(&stats, b"124").unwrap();
    assert!(validate_manifest(&p).is_err());
}

#[test]
fn account_handover_round_trips_an_emoji_in_the_world_name() {
    let root = Sandbox::new();
    let a = ctx(1, "1.20.1");
    let b = ctx(2, "1.20.1");
    let p = world(&root, &a, "Мир😀");
    let path = p.join("level.dat");
    let mut level = Nbt::read(&path).unwrap();
    let mut payload = vec![0, 6];
    payload.extend_from_slice(b"\xed\xa0\xbd\xed\xb8\x80");
    let name = Tag::Value(8, payload);
    level
        .root
        .ensure_group("Data")
        .unwrap()
        .set("LevelName", name.clone());
    atomic(&path, &level.encode().unwrap()).unwrap();
    for current in [&b, &a] {
        prepare_launch(&root, &root.join("game"), current).unwrap();
        let saved = Nbt::read(&path).unwrap();
        assert_eq!(
            saved.root.group("Data").unwrap().unwrap().get("LevelName"),
            Some(&name)
        );
    }
}
