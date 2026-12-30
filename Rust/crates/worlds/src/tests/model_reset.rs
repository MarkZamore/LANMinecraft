use super::*;
use sha2::{Digest, Sha256};

const TOKEN: &str = "Packs/Pack/launcher/player-model-reset.txt";
const MARKER: &str = ".player-model-reset";
const CHILD: &str = "LM_WORLD_RESET_CRASH";

#[cfg(windows)]
#[test]
fn model_reset_pins_playerdata_independently_of_session_lock() {
    let root = Sandbox::new();
    let world = standard_with_manifest(&root);
    let data = world.join("playerdata");
    let moved = world.join("relocated");
    let lease = crate::model_reset::lease(&root, &world).unwrap();
    assert!(fs::rename(&data, &moved).is_err());
    drop(lease);
    fs::rename(&data, &moved).unwrap();
    fs::rename(&moved, &data).unwrap();
    assert!(player_file(&world).is_file());
}

fn foreign(root: &Path, version: &str, name: &str) -> PathBuf {
    let c = ctx(17, version);
    let path = world(root, &c, name);
    let dest = for_build(root, "Соседняя сборка").unwrap().join(name);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    rename_new(&path, &dest).unwrap();
    let mut m = read_metadata(&dest).unwrap().unwrap();
    m.build_relative_path = "Соседняя сборка".into();
    json(&dest.join(METADATA), &m).unwrap();
    dest
}

fn standard_with_manifest(root: &Path) -> PathBuf {
    let mut owner = ctx(17, "1.20.1");
    owner.build_relative_path = "Соседняя сборка".into();
    let path = foreign(root, "1.20.1", "Сохранение");
    profiles::prepare_all(root, std::slice::from_ref(&path), &owner).unwrap();
    let mut m: serde_json::Value = read_json(&path.join(PLAYERS)).unwrap();
    m["otherField"] = serde_json::json!({"nested":17});
    m["players"][0]["files"][0]["custom"] = true.into();
    json(&path.join(PLAYERS), &m).unwrap();
    atomic(
        &path.join(MARKER),
        format!("{}\r\n", "a".repeat(64)).as_bytes(),
    )
    .unwrap();
    path
}
fn player_file(world: &Path) -> PathBuf {
    world.join(format!(
        "playerdata/{}.dat",
        ctx(17, "1.20.1").minecraft_uuid()
    ))
}
fn check_disabled(player: &Compound) {
    let model = player
        .group("neoforge:attachments")
        .unwrap()
        .unwrap()
        .group("yes_steve_model:model_id")
        .unwrap()
        .unwrap();
    assert_eq!(model.get("disabled"), Some(&Tag::Value(1, vec![1])));
    for k in ["model_id", "select_texture"] {
        assert_eq!(
            model.get(k),
            Some(&Tag::Value(8, b"\0\x07default".to_vec()))
        );
    }
    assert_eq!(
        player.get("XpLevel"),
        Some(&Tag::Value(3, 17i32.to_be_bytes().to_vec()))
    );
}
fn check_level(world: &Path) {
    let level = Nbt::read(&world.join("level.dat")).unwrap();
    check_disabled(
        level
            .root
            .group("Data")
            .unwrap()
            .unwrap()
            .group("Player")
            .unwrap()
            .unwrap(),
    );
}

#[test]
fn later_edits_block_automatic_rollback_and_another_launch() {
    let root = Sandbox::new();
    let world = standard_with_manifest(&root);
    let marker = world.join(MARKER);
    let old = fs::read(&marker).unwrap();
    let mut tx = transaction::Tx::new(&root, crate::model_reset::OPERATION).unwrap();
    tx.replace_verified(&marker, Some(&old), b"new").unwrap();
    atomic(&marker, b"later user change").unwrap();
    drop(tx);
    assert_eq!(
        transaction::ensure_reset_idle(&root).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        recover(&root).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(fs::read(&marker).unwrap(), b"later user change");
}

#[test]
fn reset_fixture_matches_558_nbt_and_marker() {
    let root = Sandbox::new();
    let world = standard_with_manifest(&root);
    let fixture = root.join("model-558");
    let token = "\u{feff}  слой 2 \r\n".as_bytes();
    atomic(&root.join(TOKEN), token).unwrap();
    let player = player_file(&world);
    for file in [&world.join("level.dat"), &player] {
        let mut nbt = Nbt::read(file).unwrap();
        let p = if file == &player {
            &mut nbt.root
        } else {
            nbt.root
                .ensure_group("Data")
                .unwrap()
                .ensure_group("Player")
                .unwrap()
        };
        let attachments = p.ensure_group("neoforge:attachments").unwrap();
        attachments.ensure_group("cataclysm:hook_falling").unwrap();
        let model = attachments
            .ensure_group("yes_steve_model:model_id")
            .unwrap();
        model.set("model_id", Tag::Value(8, b"\0\x08disabled".to_vec()));
        atomic(file, &nbt.encode().unwrap()).unwrap();
    }
    let mut owner = ctx(17, "1.20.1");
    owner.build_relative_path = "Соседняя сборка".into();
    profiles::prepare_all(&root, std::slice::from_ref(&world), &owner).unwrap();
    let compare = std::env::var_os("LM_COMPARE_558").is_some_and(|s| s == "1");
    let reference = fixture.join("World");
    if compare {
        atomic(&fixture.join("Pack/launcher/player-model-reset.txt"), token).unwrap();
        for p in [world.join("level.dat"), world.join(MARKER), player.clone()] {
            atomic(
                &reference.join(p.strip_prefix(&world).unwrap()),
                &fs::read(p).unwrap(),
            )
            .unwrap();
        }
        let result = std::process::Command::new("pwsh")
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/Compare-Reset558.ps1"))
            .arg(&fixture)
            .env("TMP", root.as_os_str())
            .env("TEMP", root.as_os_str())
            .output()
            .unwrap();
        assert!(
            result.status.success() && String::from_utf8_lossy(&result.stdout).contains("PASS"),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
    }
    let notes = crate::model_reset::run(&root, "Pack");
    assert!(notes.is_empty(), "{notes:?}");
    check_level(&world);
    let player = Nbt::read(&player).unwrap();
    check_disabled(&player.root);
    assert!(
        player
            .root
            .group("neoforge:attachments")
            .unwrap()
            .unwrap()
            .group("cataclysm:hook_falling")
            .unwrap()
            .is_some()
    );
    if compare {
        assert_eq!(
            Nbt::read(&reference.join("level.dat")).unwrap(),
            Nbt::read(&world.join("level.dat")).unwrap()
        );
        assert_eq!(Nbt::read(&player_file(&reference)).unwrap(), player);
        assert_eq!(
            fs::read(reference.join(MARKER)).unwrap(),
            fs::read(world.join(MARKER)).unwrap()
        );
    }
}

#[test]
fn explicit_token_covers_other_packs_without_reassigning_owners() {
    let root = Sandbox::new();
    let standard = standard_with_manifest(&root);
    let legacy = foreign(&root, "1.6.4", "Старый мир");
    let nested = foreign(&root, "26.3", "Новый мир");
    let nested_player = children(&nested.join("players/data"))
        .unwrap()
        .pop()
        .unwrap();
    let nested_before =
        [nested.join("level.dat"), nested_player].map(|p| (p.clone(), hash(&p).unwrap()));
    let backup = foreign(&root, "1.20.1", "Мир.backup-42");
    let backup_sha = hash(&backup.join("level.dat")).unwrap();
    let untouched = standard.join(METADATA);
    let metadata = fs::read(&untouched).unwrap();
    let before = hash(&player_file(&standard)).unwrap();
    let game = root.join("game");
    let run = || prepare_launch(&root, &game, &ctx(3, "1.20.1")).unwrap();
    assert!(run().model_reset_warnings().is_empty());
    assert_eq!(hash(&player_file(&standard)).unwrap(), before);
    atomic(&root.join(TOKEN), "\u{feff}  новый  \r\n".as_bytes()).unwrap();
    let session = run();
    assert!(
        session.model_reset_warnings().is_empty(),
        "{:?}",
        session.model_reset_warnings()
    );
    let stamp = format!("{:x}\r\n", Sha256::digest("новый".as_bytes()));
    for p in [&legacy, &standard, &nested] {
        assert_eq!(fs::read_to_string(p.join(MARKER)).unwrap(), stamp);
        assert!(!p.join("session.lock").exists());
    }
    check_level(&standard);
    check_level(&legacy);
    check_disabled(&Nbt::read(&player_file(&standard)).unwrap().root);
    let manifest: serde_json::Value = read_json(&standard.join(PLAYERS)).unwrap();
    assert_eq!(
        manifest["currentHolderUuid"],
        ctx(17, "1.20.1").minecraft_uuid()
    );
    assert_eq!(manifest["otherField"]["nested"], 17);
    assert_eq!(manifest["players"][0]["files"][0]["custom"], true);
    validate_manifest(&standard).unwrap();
    assert_eq!(fs::read(&untouched).unwrap(), metadata);
    assert!(!legacy.join(PLAYERS).exists());
    for (p, sha) in nested_before {
        assert_eq!(hash(&p).unwrap(), sha)
    }
    assert_eq!(hash(&backup.join("level.dat")).unwrap(), backup_sha);
    assert!(!backup.join(MARKER).exists());
}

#[test]
fn reset_defers_busy_unknown_and_malformed_worlds_and_retries() {
    let root = Sandbox::new();
    let busy = foreign(&root, "1.20.1", "Занят");
    let newer = foreign(&root, "1.20.1", "Схема");
    let owner = foreign(&root, "1.20.1", "Профиль");
    let broken = foreign(&root, "1.20.1", "Битый");
    let good = foreign(&root, "1.20.1", "Целый");
    atomic(&busy.join("session.lock"), b"occupied").unwrap();
    let lock = lock_closed(&busy).unwrap();
    for (p, f) in [(&newer, METADATA), (&owner, PLAYERS)] {
        atomic(&p.join(f), br#"{"schemaVersion":65535}"#).unwrap();
    }
    let encoded = Nbt::read(&broken.join("level.dat"))
        .unwrap()
        .root
        .group("Data")
        .unwrap()
        .unwrap()
        .group("Player")
        .unwrap()
        .unwrap()
        .clone();
    let member = broken.join("playerdata/Steve.DAT");
    atomic(
        &member,
        &Nbt {
            name: vec![],
            root: encoded,
        }
        .encode()
        .unwrap(),
    )
    .unwrap();
    let member_hash = hash(&member).unwrap();
    atomic(&broken.join("level.dat"), b"broken").unwrap();
    let originals = [&busy, &newer, &owner, &broken].map(|p| hash(&p.join("level.dat")).unwrap());
    atomic(&root.join(TOKEN), b"trigger").unwrap();
    let run = || prepare_launch(&root, &root.join("game"), &ctx(2, "1.20.1")).unwrap();
    let session = run();
    assert_eq!(
        session.model_reset_warnings().len(),
        4,
        "{:?}",
        session.model_reset_warnings()
    );
    for (p, old) in [&busy, &newer, &owner, &broken].into_iter().zip(originals) {
        assert_eq!(hash(&p.join("level.dat")).unwrap(), old);
        assert!(!p.join(MARKER).exists());
    }
    assert_eq!(hash(&member).unwrap(), member_hash);
    check_level(&good);
    drop(lock);
    assert_eq!(run().model_reset_warnings().len(), 3);
    assert_eq!(fs::read(busy.join("session.lock")).unwrap(), b"occupied");
    check_level(&busy);
    for (p, f) in [(&newer, METADATA), (&owner, PLAYERS)] {
        assert_eq!(fs::read(p.join(f)).unwrap(), br#"{"schemaVersion":65535}"#);
    }
}

#[cfg(windows)]
#[test]
fn linked_playerdata_and_hardlinked_profiles_never_cross_the_save_boundary() {
    let root = Sandbox::new();
    let linked = foreign(&root, "1.20.1", "Ссылка");
    let alias = foreign(&root, "1.20.1", "Копия");
    let other = foreign(&root, "1.20.1", "Временный");
    let outside = root.join("outside");
    rename_new(&other, &outside).unwrap();
    let source = outside.join("level.dat");
    let initial = hash(&source).unwrap();
    atomic(&root.join(TOKEN), b"trigger").unwrap();
    fs::create_dir(alias.join("playerdata")).unwrap();
    fs::hard_link(&source, alias.join("playerdata/test.dat")).unwrap();
    junction::create(&outside, linked.join("playerdata")).unwrap();
    let notes = crate::model_reset::run(&root, "Pack");
    fs::remove_dir(linked.join("playerdata")).unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert_eq!(hash(&source).unwrap(), initial);
    assert_eq!(hash(&alias.join("playerdata/test.dat")).unwrap(), initial);
    assert!(!linked.join(MARKER).exists());
    assert!(!alias.join(MARKER).exists());
}

fn snapshot(world: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    [
        player_file(world),
        world.join("level.dat"),
        world.join(PLAYERS),
        world.join(MARKER),
    ]
    .into_iter()
    .map(|p| (p.clone(), fs::read(p).unwrap()))
    .collect()
}

#[test]
fn interrupted_reset_restores_nbt_manifest_and_marker_before_retry() {
    if let Some(folder) = std::env::var_os(CHILD) {
        let root = PathBuf::from(folder);
        let allowed = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(3)
            .unwrap()
            .join("artifacts/agent-runs/rust-migration/worlds");
        assert_eq!(root.parent(), Some(allowed.as_path()));
        guard(&allowed, &root).unwrap();
        assert!(
            filename(&root)
                .unwrap()
                .strip_prefix("Тест миров ")
                .is_some_and(|s| Uuid::parse_str(s).is_ok())
        );
        panic!(
            "reset did not exit: {:?}",
            crate::model_reset::run(&root, "Pack")
        );
    }
    for corruption in [false, true] {
        let root = Sandbox::new();
        let world = standard_with_manifest(&root);
        let before = snapshot(&world);
        atomic(&root.join(TOKEN), b"trigger").unwrap();
        // Keep the process handle open throughout recovery. Windows can still
        // resolve the PID even after a successful wait for the crashed child.
        let mut child=std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("tests::model_reset::interrupted_reset_restores_nbt_manifest_and_marker_before_retry")
            .env(CHILD,root.as_os_str())
            .stdout(std::process::Stdio::null())
            .spawn().unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(78));
        let staged = snapshot(&world);
        assert!(before.iter().zip(&staged).all(|(a, b)| a != b));
        let journals = root.join("Personal/ProfileTransactions");
        if corruption {
            let journal = children(&journals).unwrap().pop().unwrap();
            atomic(&journal.join("000000.backup"), b"untrusted").unwrap();
            recover(&root).unwrap();
            assert_eq!(snapshot(&world), staged);
            assert_eq!(children(&journals.join("Quarantine")).unwrap().len(), 1);
        } else {
            atomic(&world.join("session.lock"), b"occupied").unwrap();
            let lease = lock_closed(&world).unwrap();
            assert_eq!(
                recover(&root).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert_eq!(snapshot(&world), staged);
            drop(lease);
            recover(&root).unwrap();
            assert_eq!(snapshot(&world), before);
            validate_manifest(&world).unwrap();
            assert!(crate::model_reset::run(&root, "Pack").is_empty());
            check_level(&world);
            validate_manifest(&world).unwrap();
        }
        drop(child);
    }
}
