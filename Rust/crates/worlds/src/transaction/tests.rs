use super::*;
use crate::tests::Sandbox;

fn interrupt(mut tx: Tx<'_>) -> PathBuf {
    tx.data.owner_process_id = 0;
    json(&tx.folder.join(LOG), &tx.data).unwrap();
    tx.active = false;
    tx.folder.clone()
}

#[test]
fn preflight_rejects_the_entire_transaction_before_any_write() {
    for case in [
        "broken backup",
        "changed original",
        "missing original",
        "changed new",
        "missing checksum",
        "mismatched paths",
        "duplicate path",
    ] {
        let root = Sandbox::new();
        let level = root.join("Worlds/Pack/Мир/level.dat");
        let new = root.join("Worlds/Pack/Мир/playerdata/new.dat");
        atomic(&level, b"original").unwrap();
        let mut tx = Tx::new(&root, "Prepare worlds for launch").unwrap();
        tx.write(&level, b"staged").unwrap();
        tx.write(&new, b"new").unwrap();
        match case {
            "broken backup" => atomic(&tx.folder.join("000000.backup"), b"truncated").unwrap(),
            "changed original" => atomic(&level, b"later save").unwrap(),
            "missing original" => fs::remove_file(&level).unwrap(),
            "changed new" => atomic(&new, b"later player data").unwrap(),
            "missing checksum" => tx.data.entries[0].written_sha256 = None,
            "mismatched paths" => {
                tx.data.entries[0].relative_path = Some("Worlds/Pack/B/level.dat".into())
            }
            "duplicate path" => {
                tx.data.entries[1].relative_path = None;
                tx.data.entries[1].path = level.clone();
            }
            _ => unreachable!(),
        }
        let folder = interrupt(tx);
        let files = || [fs::read(&level).ok(), fs::read(&new).ok()];
        let before = files();
        let log = fs::read(folder.join(LOG)).unwrap();
        let backup = fs::read(folder.join("000000.backup")).unwrap();
        for _ in 0..2 {
            recover(&root).unwrap();
            assert_eq!(files(), before, "{case}");
            let quarantine = children(&root.join(FOLDER).join("Quarantine")).unwrap();
            assert_eq!(quarantine.len(), 1, "{case}");
            assert_eq!(fs::read(quarantine[0].join(LOG)).unwrap(), log, "{case}");
            assert_eq!(
                fs::read(quarantine[0].join("000000.backup")).unwrap(),
                backup,
                "{case}"
            );
        }
    }
}

#[test]
fn missing_only_digest_cannot_downgrade_a_new_journal_to_558() {
    let root = Sandbox::new();
    let level = root.join("Worlds/Pack/Мир/level.dat");
    let mut tx = Tx::new(&root, "Prepare worlds for launch").unwrap();
    tx.write(&level, b"first save").unwrap();
    tx.data.entries[0].written_sha256 = None;
    interrupt(tx);
    recover(&root).unwrap();
    assert_eq!(fs::read(level).unwrap(), b"first save");
    assert!(root.join(FOLDER).join("Quarantine").is_dir());
}

#[test]
fn resume_before_publication_and_mid_rollback_of_a_transfer() {
    for existed in [false, true] {
        let root = Sandbox::new();
        let world = root.join(format!(
            "Personal/Transfers/{}/snapshot",
            Uuid::new_v4().simple()
        ));
        let level = world.join("level.dat");
        let player = world.join("playerdata/profile.dat");
        let meta = world.join(METADATA);
        atomic(&level, b"original").unwrap();
        if existed {
            atomic(&meta, b"old metadata").unwrap();
        }
        let mut tx = Tx::new(&root, "Prepare world transfer").unwrap();
        tx.write(&level, b"in progress").unwrap();
        tx.write(&player, b"temporary").unwrap();
        let before = file_digest(&meta).unwrap();
        tx.track(&meta, before.as_deref(), &digest(b"never published"))
            .unwrap();
        let folder = interrupt(tx);
        fs::remove_file(&player).unwrap(); // rollback already undid one write
        for _ in 0..2 {
            recover(&root).unwrap();
            assert_eq!(fs::read(&level).unwrap(), b"original");
            assert!(!player.exists());
            assert_eq!(file_digest(&meta).unwrap(), before);
            assert!(!folder.exists());
            assert!(!root.join(FOLDER).join("Quarantine").exists());
        }
    }
}

#[test]
fn recovery_558_keeps_displaced_bytes_and_never_replaces_an_earlier_rescue() {
    for conflict in [false, true] {
        let root = Sandbox::new();
        let name = Uuid::new_v4().simple().to_string();
        let folder = root.join(FOLDER).join(&name);
        let keep = root.join("Personal/Backups/ProfileRecovery").join(&name);
        let level = root.join("Worlds/Pack/Мир/level.dat");
        let player = root.join("Worlds/Pack/Мир/players/new.dat");
        atomic(&level, b"current level").unwrap();
        atomic(&player, b"current player").unwrap();
        atomic(&folder.join("000000.backup"), b"prior").unwrap();
        let legacy = serde_json::json!({
            "schemaVersion": 2, "operation": "Prepare worlds for launch",
            "state": "Active", "createdAtUtc": now(), "ownerProcessId": 0,
            "entries": [
                {"path":level,"existed":true,"backupFile":"000000.backup","lastWriteUtc":now(),"attributes":128},
                {"path":player,"existed":false,"backupFile":"000001.backup"}
            ]
        });
        json(&folder.join(LOG), &legacy).unwrap();
        let log = fs::read(folder.join(LOG)).unwrap();
        if conflict {
            atomic(&keep.join("000001.backup"), b"earlier rescue").unwrap();
        }
        for _ in 0..2 {
            recover(&root).unwrap();
            assert_eq!(fs::read(keep.join(LOG)).unwrap(), log);
            assert_eq!(
                fs::read(keep.join("000000.backup")).unwrap(),
                b"current level"
            );
            if conflict {
                assert_eq!(
                    fs::read(keep.join("000001.backup")).unwrap(),
                    b"earlier rescue"
                );
                assert_eq!(fs::read(&level).unwrap(), b"current level");
                assert_eq!(fs::read(&player).unwrap(), b"current player");
                assert!(root.join(FOLDER).join("Quarantine").is_dir());
            } else {
                assert_eq!(
                    fs::read(keep.join("000001.backup")).unwrap(),
                    b"current player"
                );
                assert_eq!(fs::read(&level).unwrap(), b"prior");
                assert!(!player.exists());
                assert!(!root.join(FOLDER).join("Quarantine").exists());
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn rollback_publishes_original_times_and_leaves_unchanged_saves_alone() {
    use std::os::windows::fs::{FileTimesExt, MetadataExt};
    let root = Sandbox::new();
    let level = root.join("Worlds/Pack/A/level.dat");
    let other = root.join("Worlds/Pack/B/level.dat");
    let time = |value| SystemTime::from(parse_time(value).unwrap());
    let stamp_file = |p: &Path, modified| {
        let times = fs::FileTimes::new()
            .set_created(time("2001-01-01T00:00:00Z"))
            .set_modified(time(modified));
        File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_times(times)
            .unwrap();
    };
    let attributes = |p: &Path| {
        let info = fs::metadata(p).unwrap();
        (
            info.creation_time(),
            info.last_write_time(),
            info.file_attributes(),
        )
    };
    for path in [&level, &other] {
        atomic(path, b"old").unwrap();
        stamp_file(path, "2002-02-02T00:00:00Z");
    }
    let before = attributes(&level);
    let mut tx = Tx::new(&root, "Prepare worlds for launch").unwrap();
    tx.write(&level, b"new").unwrap();
    tx.track(&other, Some(&digest(b"old")), &digest(b"pending"))
        .unwrap();
    // Simulate a newer timestamp on the same bytes. This entry must not
    // be rewritten solely because it has a different last-write time.
    stamp_file(&other, "2012-12-12T00:00:00Z");
    let unchanged = attributes(&other);
    let folder = interrupt(tx);
    let log: Journal = read_json(&folder.join(LOG)).unwrap();
    let file = RestoreFile {
        path: level.clone(),
        backup: folder.join("000000.backup"),
        entry: &log.entries[0],
        original: Some(digest(b"old")),
        current: Some(digest(b"new")),
    };
    let stage = folder.join(".interrupted.tmp");
    file.stage(&stage, File::create_new(&stage).unwrap())
        .unwrap();
    assert_eq!(attributes(&stage), before);
    assert_eq!(fs::read(&level).unwrap(), b"new");
    recover(&root).unwrap();
    assert_eq!(attributes(&level), before);
    assert_eq!(fs::read(&level).unwrap(), b"old");
    assert_eq!(attributes(&other), unchanged);
    assert!(!folder.exists());
}

#[cfg(windows)]
#[test]
fn transient_sharing_violation_keeps_journal_until_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    let root = Sandbox::new();
    let level = root.join("Worlds/Pack/Мир/level.dat");
    atomic(&level, b"before").unwrap();
    let mut tx = Tx::new(&root, "Prepare worlds for launch").unwrap();
    tx.write(&level, b"after").unwrap();
    let folder = interrupt(tx);
    let held = File::options()
        .read(true)
        .share_mode(0)
        .open(&level)
        .unwrap();
    assert_eq!(
        recover(&root).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(folder.join(LOG).is_file());
    drop(held);
    recover(&root).unwrap();
    assert_eq!(fs::read(&level).unwrap(), b"before");
    assert!(!folder.exists());
}

#[cfg(windows)]
#[test]
fn reused_pid_does_not_hide_the_interrupted_transaction() {
    let root = Sandbox::new();
    let mut tx = Tx::new(&root, "Prepare worlds for launch").unwrap();
    assert!(live(&tx.data));
    tx.data.owner_process_started_at_utc = "2001-01-01T00:00:00Z".into();
    assert!(!live(&tx.data));
}
