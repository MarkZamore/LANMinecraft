use super::*;
use crate::playtime::fixture::Fixture;
use serde_json::json;

mod progress;

fn fixture() -> (Fixture, Store) {
    let root = Fixture::new();
    let mut store = Store::open(&root.0, EXE).unwrap();
    store.release_floor = 558;
    store.root.write_atomic(EXE, b"installed version").unwrap();
    (root, store)
}

fn release(n: u32, payload: &[u8]) -> Manifest {
    Manifest {
        schema_version: 2,
        commit_sha: format!("{n:040x}"),
        release_number: n,
        version: n.to_string(),
        published_at_utc: String::new(),
        asset_name: EXE.into(),
        sha256: bytes_hash(payload),
        size_bytes: payload.len() as u64,
    }
}

fn publish(dir: &Dir, n: u32, payload: &[u8]) -> Manifest {
    let manifest = release(n, payload);
    dir.write_atomic(EXE, payload).unwrap();
    dir.write_atomic(POINTER, &serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    manifest
}

fn transaction(store: &Store) -> Transaction {
    let target = publish(&store.updates.child("Ready").unwrap(), 560, b"new version");
    transaction_for(store, target)
}

fn transaction_for(store: &Store, target: Manifest) -> Transaction {
    let mut tx = Transaction {
        phase: Phase::Trying,
        name: EXE.into(),
        target,
        previous: bytes_hash(b"installed version"),
        restart: true,
        source_pid: std::process::id(),
        source_born: process(std::process::id()).unwrap().1,
        helper_pid: 0,
        helper_born: 0,
        backup_slot: 0,
    };
    tx.choose_backup(store).unwrap();
    tx
}

fn date(t: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339()
}

#[test]
fn r04_torn_and_stale_558_journals_do_not_block_ui() {
    let (_root, store) = fixture();
    for body in [b"{\"status\":\"Applying\"".to_vec(), vec![b' '; 65537]] {
        store.updates.write_atomic(JOURNAL, &body).unwrap();
        assert_eq!(
            prestart_store(&store, "current", false).unwrap(),
            Startup::Continue
        );
        assert_eq!(store.updates.bytes(JOURNAL, 70000).unwrap().unwrap(), body);
    }
    let now = SystemTime::now();
    let write = |status: &str, id: u32, start: SystemTime, end: SystemTime| {
        let doc = json!({"status":status,"helperProcessId":id,
            "startedAtUtc":date(start),"updatedAtUtc":date(end)});
        let bytes = [b"\xef\xbb\xbf".as_slice(), doc.to_string().as_bytes()].concat();
        store.updates.write_atomic(JOURNAL, &bytes).unwrap();
    };
    write("Scheduled", 0, now, now);
    assert!(store.legacy_active().unwrap());
    let past = now - Duration::from_secs(121);
    write("Scheduled", 0, past, past);
    assert!(!store.legacy_active().unwrap());
    let pid = std::process::id();
    let birth = process(pid).unwrap().1;
    let started = UNIX_EPOCH + Duration::from_nanos((birth - 116_444_736_000_000_000) * 100);
    write(
        "Applying",
        pid,
        started - Duration::from_secs(1),
        SystemTime::now(),
    );
    assert_eq!(
        prestart_store(&store, "current", false).unwrap(),
        Startup::Exit
    );
    assert!(store.updates.read(RESTART).unwrap().is_some());
    write(
        "Applying",
        pid,
        started - Duration::from_secs(2),
        started - Duration::from_secs(1),
    );
    assert_eq!(
        prestart_store(&store, "current", false).unwrap(),
        Startup::Continue
    );
    write("Applying", pid, past - Duration::from_secs(600), past);
    assert!(!store.legacy_active().unwrap());
}

#[test]
fn r04_exclusive_ready_lock_defers_startup_without_losing_the_candidate() {
    use std::os::windows::fs::OpenOptionsExt;
    for name in [POINTER, EXE] {
        let (_root, store) = fixture();
        let ready = store.updates.child("Ready").unwrap();
        let target = publish(&ready, 559, b"verified candidate");
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(ready.path.join(name))
            .unwrap();
        for game in [false, true] {
            assert!(matches!(
                prestart_store(&store, "current", game).unwrap(),
                Startup::Continue
            ));
            assert!(store.transaction().unwrap().is_none());
            assert!(store.updates.read("update.log").unwrap().is_some());
            assert!(store.ready("current").is_err());
        }
        drop(held);
        assert_eq!(pair(&ready).unwrap(), Some(target));
        assert!(matches!(
            prestart_store(&store, "current", true).unwrap(),
            Startup::WaitForGame
        ));
        assert!(store.transaction().unwrap().is_none());
    }
}

#[test]
fn r04_ready_preserves_newest_and_does_not_reinstall_stale_pairs() {
    let (_root, store) = fixture();
    let ready = store.updates.child("Ready").unwrap();
    let previous = store
        .updates
        .child(".previous-0123456789abcdef0123456789abcdef")
        .unwrap();
    let staged = store
        .updates
        .child(".ready-12345678901234567890123456789012")
        .unwrap();
    let latest = publish(&ready, 560, b"new version");
    publish(&previous, 559, b"previous");
    publish(&staged, 560, b"new version");
    publish(&store.updates, 558, b"flat");
    previous.write_atomic("note.txt", b"unknown").unwrap();
    assert_eq!(
        prestart_store(&store, "current", true).unwrap(),
        Startup::WaitForGame
    );
    assert!(store.transaction().unwrap().is_none());
    assert_eq!(pair(&ready).unwrap().as_ref(), Some(&latest));
    for d in [&previous, &staged, &store.updates] {
        assert!(d.read(EXE).unwrap().is_none());
        assert!(d.read(POINTER).unwrap().is_none());
    }
    assert_eq!(previous.bytes("note.txt", 32).unwrap().unwrap(), b"unknown");
    assert!(store.ready(&latest.commit_sha).unwrap().is_none());
    assert!(store.ready(&latest.commit_sha).unwrap().is_none());
}

#[test]
fn r04_interrupted_promote_keeps_verified_source_and_ignores_partial_download() {
    let (_root, store) = fixture();
    let ready = store.updates.child("Ready").unwrap();
    let staged = store
        .updates
        .child(".ready-12345678901234567890123456789012")
        .unwrap();
    let partial = store.updates.child(".ready-partial").unwrap();
    publish(&ready, 559, b"previous");
    let latest = publish(&staged, 560, b"new");
    ready.write_atomic(EXE, b"new").unwrap(); // EXE replaced, pointer still old
    partial.write_atomic(EXE, b"incomplete").unwrap();
    assert_eq!(store.ready("current").unwrap().as_ref(), Some(&latest));
    assert!(pair(&staged).unwrap().is_none());
    assert_eq!(pair(&ready).unwrap().as_ref(), Some(&latest));
    assert_eq!(partial.bytes(EXE, 128).unwrap().unwrap(), b"incomplete");
}

#[test]
fn r04_confirmed_cleanup_resumes_after_loss_of_backup_without_rollback() {
    let (_root, store) = fixture();
    let tx = transaction(&store);
    apply(&store, &tx).unwrap();
    store.save(&tx).unwrap();
    // Keep the restart marker open to interrupt cleanup after backup deletion.
    store.updates.write_atomic(RESTART, b"1").unwrap();
    let lock = store.updates.read(RESTART).unwrap().unwrap();
    confirm_store(&store).unwrap();
    assert_eq!(
        store.transaction().unwrap().unwrap().phase,
        Phase::Confirmed
    );
    assert!(store.updates.read(BACKUP).unwrap().is_none());
    drop(lock);
    assert_eq!(
        prestart_store(&store, &tx.target.commit_sha, false).unwrap(),
        Startup::Continue
    );
    assert!(store.transaction().unwrap().is_none());
    assert!(matches_hash(&store.root, EXE, &tx.target.sha256).unwrap());
}

#[test]
fn r04_pre_confirmed_journal_without_backup_never_enters_a_rollback_loop() {
    for phase in [Phase::Trying, Phase::Rollback] {
        let (_root, store) = fixture();
        let mut tx = transaction(&store);
        apply(&store, &tx).unwrap();
        store.updates.remove(BACKUP).unwrap();
        tx.phase = phase;
        // Old Rust journal predates both backupSlot and Confirmed.
        let mut old = serde_json::to_value(&tx).unwrap();
        old.as_object_mut().unwrap().remove("backupSlot");
        store
            .updates
            .write_atomic(TRANSITION, &serde_json::to_vec(&old).unwrap())
            .unwrap();
        assert_eq!(
            prestart_store(&store, &tx.target.commit_sha, false).unwrap(),
            Startup::Continue
        );
        assert_eq!(store.transaction().unwrap().unwrap().phase, Phase::Trying);
        confirm_store(&store).unwrap();
        assert!(store.transaction().unwrap().is_none());
        assert!(matches_hash(&store.root, EXE, &tx.target.sha256).unwrap());
    }
}

#[test]
fn r04_scheduled_target_survives_live_helper_but_reused_pid_does_not_block() {
    let (_root, store) = fixture();
    let mut tx = transaction(&store);
    tx.phase = Phase::Scheduled;
    tx.helper_pid = std::process::id();
    tx.helper_born = process(tx.helper_pid).unwrap().1;
    store.save(&tx).unwrap();
    assert_eq!(
        prestart_store(&store, "current", false).unwrap(),
        Startup::Exit
    );
    assert_eq!(
        store.transaction().unwrap().unwrap().phase,
        Phase::Scheduled
    );
    assert_eq!(store.updates.bytes(RESTART, 1).unwrap().unwrap(), b"1");
    tx.helper_born -= 1;
    store.save(&tx).unwrap();
    assert_eq!(
        prestart_store(&store, "current", false).unwrap(),
        Startup::Continue
    );
    assert!(store.transaction().unwrap().is_none());
    assert!(store.updates.read(RESTART).unwrap().is_none());
    assert!(matches_hash(&store.root, EXE, &tx.previous).unwrap());
    assert!(store.updates.read(BLOCKED).unwrap().is_none());
    assert_eq!(store.ready("current").unwrap(), Some(tx.target));
}

#[test]
fn r04_interrupted_apply_preserves_ready_until_a_later_retry() {
    let (_root, store) = fixture();
    let mut tx = transaction(&store);
    tx.phase = Phase::Applying;
    store.save(&tx).unwrap();
    store
        .updates
        .write_atomic(CANDIDATE, b"new version")
        .unwrap();
    assert_eq!(
        prestart_store(&store, "current", false).unwrap(),
        Startup::Continue
    );
    assert!(store.transaction().unwrap().is_none());
    assert!(store.updates.read(BLOCKED).unwrap().is_none());
    assert!(store.updates.read(CANDIDATE).unwrap().is_none());
    assert_eq!(store.ready("current").unwrap(), Some(tx.target.clone()));
    assert_eq!(
        prestart_store(&store, "current", true).unwrap(),
        Startup::WaitForGame
    );
}

#[test]
fn r04_busy_exe_does_not_blacklist_an_untried_candidate() {
    let (_root, store) = fixture();
    let mut tx = transaction(&store);
    tx.phase = Phase::Applying;
    store.save(&tx).unwrap();
    let busy = store.root.read(EXE).unwrap().unwrap();
    assert!(apply(&store, &tx).is_err());
    store.fail(&tx).unwrap();
    assert!(store.transaction().unwrap().is_none());
    assert!(store.updates.read(BLOCKED).unwrap().is_none());
    assert!(matches_hash(&store.root, EXE, &tx.previous).unwrap());
    assert_eq!(store.ready("current").unwrap(), Some(tx.target.clone()));
    drop(busy);
    apply(&store, &tx).unwrap();
    assert!(matches_hash(&store.root, EXE, &tx.target.sha256).unwrap());
    assert!(matches_hash(&store.updates, &tx.backup_name(), &tx.previous).unwrap());
}

#[test]
fn r04_legacy_backup_survives_apply_and_rollback_even_if_blocked_cannot_be_written() {
    let (_root, store) = fixture();
    store
        .updates
        .write_atomic(BACKUP, b"original 558 backup")
        .unwrap();
    let tx = transaction(&store);
    assert_ne!(tx.backup_name(), BACKUP);
    store.save(&tx).unwrap();
    apply(&store, &tx).unwrap();
    store.updates.child(BLOCKED).unwrap();
    store.fail(&tx).unwrap();
    assert!(matches_hash(&store.root, EXE, &tx.previous).unwrap());
    assert_eq!(
        store.updates.bytes(BACKUP, 40).unwrap().unwrap(),
        b"original 558 backup"
    );
    assert!(store.transaction().unwrap().is_none());
}

struct Channel<'a> {
    store: &'a Store,
    pointer: Manifest,
    delivery: Delivery<'a>,
    payload: &'static [u8],
    stall: bool,
    concurrent_version: Option<u32>,
}
enum Delivery<'a> {
    Normal,
    Forbid,
    Interrupt(Option<&'a AtomicBool>),
}
impl Source for Channel<'_> {
    async fn manifest(&self, _: &AtomicBool) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&self.pointer)?)
    }
    async fn download(
        &self,
        manifest: &Manifest,
        destination: &Path,
        _: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        assert_eq!(*manifest, self.pointer);
        assert!(
            !matches!(self.delivery, Delivery::Forbid),
            "unexpected download"
        );
        fs::write(destination, self.payload)?;
        progress(self.payload.len() as u64);
        if let Delivery::Interrupt(closing) = self.delivery {
            if let Some(stop) = closing {
                stop.store(true, Ordering::Release);
            }
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
        }
        if self.stall {
            std::future::pending::<()>().await;
        }
        if let Some(n) = self.concurrent_version {
            publish(
                self.store.updates.child("Ready")?.as_ref(),
                n,
                b"other transaction",
            );
        }
        Ok(())
    }
}
fn channel(store: &Store) -> Channel<'_> {
    Channel {
        store,
        pointer: release(560, b"new bytes"),
        delivery: Delivery::Normal,
        payload: b"new bytes",
        stall: false,
        concurrent_version: None,
    }
}

#[test]
fn update_paths_stay_in_the_portable_tree() -> Result<()> {
    let root = Fixture::new();
    let install = root.0.join("Игры с пробелом");
    std::fs::create_dir(&install)?;
    for bad in [
        "../outside.exe",
        r"..\outside.exe",
        r"C:\outside.exe",
        "app:alias.exe",
    ] {
        assert!(Store::open(&install, bad).is_err());
    }
    assert!(!install.join("Minecraft").exists());
    let store = Store::open(&install, EXE)?;
    let expected = install
        .canonicalize()?
        .join("Minecraft")
        .join("Personal")
        .join("Updates");
    assert_eq!(store.updates.path, expected);
    let ready = store.updates.child("Ready")?;
    for bad in [
        ".",
        "..",
        "../file",
        r"..\file",
        "data:extra",
        "file.",
        "file ",
    ] {
        assert!(ready.child(bad).is_err());
        assert!(ready.write_atomic(bad, b"wrong path").is_err());
    }
    let release = publish(&ready, 575, b"portable");
    assert_eq!(pair(&ready)?, Some(release));
    assert_eq!(
        std::fs::read(expected.join("Ready").join(EXE))?,
        b"portable"
    );
    assert!(!expected.join("file").exists());
    Ok(())
}

#[test]
fn r04_first_run_reads_channel_without_creating_any_directory() -> Result<()> {
    let root = Fixture::new();
    let dir = Dir::replacement_root(&root.0)?;
    dir.write_atomic(EXE, b"installed version")?;
    let current = format!("{:040x}", 559);
    let minecraft = root.0.join("Minecraft");
    assert_eq!(prestart(&root.0, &current, false)?, Startup::Continue);
    confirm(&root.0)?;
    assert!(!minecraft.try_exists()?);
    let (_source_root, source_store) = fixture();
    let fresh = || ChannelState::Fresh {
        root: &dir,
        name: EXE,
        floor: 559,
        prepare: &|| panic!("unexpected staging"),
    };
    for pointer in [
        release(558, b"older"),
        release(559, b"current"),
        release(560, b"installed version"),
    ] {
        let source = Channel {
            pointer,
            delivery: Delivery::Forbid,
            ..channel(&source_store)
        };
        assert!(check_channel(fresh(), &current, |_| true, || Ok(source))?.is_none());
        assert!(!minecraft.try_exists()?);
    }
    assert!(
        check_channel::<Channel>(fresh(), &current, |_| true, || anyhow::bail!("offline")).is_err()
    );
    assert!(!minecraft.try_exists()?);
    let err = check_channel(
        fresh(),
        &current,
        |p| !matches!(p.stage, Stage::Starting(_)),
        || Ok(channel(&source_store)),
    )
    .unwrap_err();
    assert!(err.is::<Cancelled>());
    assert!(!minecraft.try_exists()?);
    Ok(())
}

#[test]
fn r04_first_update_creates_store_only_after_selection_even_if_play_races() -> Result<()> {
    let (_source_root, source_store) = fixture();
    let next = env!("LAUNCHER_RELEASE").parse::<u32>()? + 1;
    for play in [false, true] {
        let root = Fixture::new();
        let dir = Dir::replacement_root(&root.0)?;
        dir.write_atomic(EXE, b"installed version")?;
        let minecraft = root.0.join("Minecraft");
        let pointer = release(next, b"new bytes");
        let source = Channel {
            pointer: pointer.clone(),
            ..channel(&source_store)
        };
        let prepare = || {
            dir.personal()?.child("Temp")?;
            Ok(())
        };
        let state = ChannelState::Fresh {
            root: &dir,
            name: EXE,
            floor: next - 1,
            prepare: &prepare,
        };
        let result = check_channel(
            state,
            "current",
            |p| {
                if matches!(p.stage, Stage::Starting(_)) {
                    assert!(!minecraft.exists());
                    if play {
                        dir.personal()
                            .unwrap()
                            .write_atomic("settings.json", b"saved")
                            .unwrap();
                    }
                }
                true
            },
            || Ok(source),
        )?;
        assert_eq!(result, Some(pointer));
        assert_eq!(Store::open(&root.0, EXE)?.ready("current")?, result);
        assert!(minecraft.join("Personal/Temp").is_dir());
        if play {
            assert_eq!(
                fs::read(minecraft.join("Personal/settings.json"))?,
                b"saved"
            );
        }
    }
    Ok(())
}
fn assert_no_staging(store: &Store) {
    assert!(fs::read_dir(&store.updates.path).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".ready-")
    }));
}

fn without_download(store: &Store, current: &str, pointer: Manifest) -> Option<Manifest> {
    check_with(
        store,
        current,
        |_| true,
        || {
            Ok(Channel {
                pointer,
                delivery: Delivery::Forbid,
                ..channel(store)
            })
        },
    )
    .unwrap()
}

#[test]
fn r04_rust_update_then_stale_latest_and_identical_exe_never_cycle() {
    let (_root, mut store) = fixture();
    let installed = Manifest::parse(crate::update::tests::RELEASE).unwrap();
    store.release_floor = installed.release_number;
    assert_eq!(installed.release_number, 574);
    assert_eq!(installed.schema_version, 2);
    assert!(without_download(&store, &installed.commit_sha, installed.clone()).is_none());
    let next = release(575, b"new bytes");
    let downloaded = check_with(
        &store,
        &installed.commit_sha,
        |_| true,
        || {
            Ok(Channel {
                pointer: next.clone(),
                ..channel(&store)
            })
        },
    )
    .unwrap();
    assert_eq!(downloaded.as_ref(), Some(&next));
    let tx = transaction_for(&store, next.clone());
    apply(&store, &tx).unwrap();
    store.save(&tx).unwrap();
    confirm_store(&store).unwrap();
    store.release_floor = 575;
    assert!(without_download(&store, &next.commit_sha, installed).is_none());
    assert!(without_download(&store, &next.commit_sha, next.clone()).is_none());
    let ready = store.updates.child("Ready").unwrap();
    // Keep an older EXE locked by a read-only handle, then retry cleanup.
    publish(&ready, 574, b"installed version");
    let lock = ready.read(EXE).unwrap().unwrap();
    assert_eq!(
        prestart_store(&store, &next.commit_sha, false).unwrap(),
        Startup::Continue
    );
    drop(lock);
    assert_eq!(
        prestart_store(&store, &next.commit_sha, false).unwrap(),
        Startup::Continue
    );
    assert!(pair(&ready).unwrap().is_none());
    let identical = publish(&ready, 576, b"new bytes");
    assert_eq!(
        prestart_store(&store, &next.commit_sha, false).unwrap(),
        Startup::Continue
    );
    assert!(without_download(&store, &next.commit_sha, identical).is_none());
    assert!(store.transaction().unwrap().is_none());
    assert!(matches_hash(&store.root, EXE, &next.sha256).unwrap());
    // Local QA also exercises two different builds of the same release.
    let mut other = release(575, b"alternate");
    other.commit_sha = "c".repeat(40);
    let selected = check_with(
        &store,
        &next.commit_sha,
        |_| true,
        || {
            Ok(Channel {
                pointer: other.clone(),
                payload: b"alternate",
                ..channel(&store)
            })
        },
    )
    .unwrap();
    assert_eq!(selected, Some(other));
}

#[test]
fn r04_disconnect_then_new_manifest_retries_with_no_partial_or_mixed_pair() {
    let (_root, store) = fixture();
    let failed = check_with(
        &store,
        "current",
        |_| true,
        || {
            Ok(Channel {
                delivery: Delivery::Interrupt(None),
                payload: b"new",
                ..channel(&store)
            })
        },
    )
    .unwrap_err();
    assert_eq!(
        failed.downcast_ref::<io::Error>().unwrap().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert_no_staging(&store);
    assert!(store.ready("current").unwrap().is_none());
    let changed = release(561, b"newer bytes");
    let second = check_with(
        &store,
        "current",
        |_| true,
        || {
            Ok(Channel {
                pointer: changed.clone(),
                payload: b"newer bytes",
                ..channel(&store)
            })
        },
    )
    .unwrap();
    assert_eq!(second, Some(changed));
    assert_eq!(store.ready("current").unwrap(), second);
    assert_no_staging(&store);
}

#[test]
fn r04_close_and_disconnect_together_cannot_turn_into_install_on_exit() {
    let (_root, store) = fixture();
    let ready = store.updates.child("Ready").unwrap();
    let cached = publish(&ready, 559, b"verified");
    let stop = AtomicBool::new(false);
    let run = || {
        check_with(
            &store,
            "current",
            |_| !stop.load(Ordering::Acquire),
            || {
                Ok(Channel {
                    delivery: Delivery::Interrupt(Some(&stop)),
                    payload: b"new",
                    ..channel(&store)
                })
            },
        )
    };
    assert!(run().unwrap_err().is::<Cancelled>());
    assert!(stop.load(Ordering::Acquire));
    assert!(run().unwrap_err().is::<Cancelled>());
    assert_eq!(pair(&ready).unwrap(), Some(cached));
    assert!(store.transaction().unwrap().is_none());
    assert_no_staging(&store);
}

#[test]
fn r04_rollback_blocks_only_the_failed_digest_then_accepts_repaired_release() {
    let (_root, mut store) = fixture();
    store.release_floor = 559;
    let tx = transaction(&store);
    apply(&store, &tx).unwrap();
    store.save(&tx).unwrap();
    store.fail(&tx).unwrap();
    assert!(matches_hash(&store.root, EXE, &tx.previous).unwrap());
    for _ in 0..2 {
        assert!(without_download(&store, "current", tx.target.clone()).is_none());
        assert_eq!(
            prestart_store(&store, "current", false).unwrap(),
            Startup::Continue
        );
    }
    let fixed = check_with(&store, "current", |_| true, || Ok(channel(&store)))
        .unwrap()
        .unwrap();
    assert_eq!(fixed.commit_sha, tx.target.commit_sha);
    assert_ne!(fixed.sha256, tx.target.sha256);
}

#[test]
fn r04_damaged_rust_journal_allows_ui_preserves_evidence_and_stops_install() {
    let (_root, store) = fixture();
    let tx = transaction(&store);
    let bad = br#"{"phase":"Trying","#;
    store.updates.write_atomic(TRANSITION, bad).unwrap();
    assert_eq!(
        prestart_store(&store, "current", false).unwrap(),
        Startup::Continue
    );
    assert!(confirm_store(&store).is_err());
    assert!(check_with(&store, "current", |_| true, || Ok(channel(&store))).is_err());
    assert_eq!(
        store.updates.bytes(TRANSITION, 65536).unwrap().unwrap(),
        bad
    );
    assert!(matches_hash(&store.root, EXE, &tx.previous).unwrap());
    assert_eq!(
        pair(&store.updates.child("Ready").unwrap()).unwrap(),
        Some(tx.target)
    );
}

#[test]
fn r04_cancel_partial_and_complete_download_never_promotes_or_returns_cached() {
    let (_root, store) = fixture();
    let ready = store.updates.child("Ready").unwrap();
    let old = publish(&ready, 559, b"old bytes");
    for stall in [true, false] {
        let mut reported = Vec::new();
        let result = check_with(
            &store,
            "current",
            |p| {
                if p.total != 0 {
                    reported.push(p.downloaded);
                }
                p.downloaded == 0
            },
            || {
                Ok(Channel {
                    stall,
                    payload: if stall { b"part" } else { b"new bytes" },
                    ..channel(&store)
                })
            },
        );
        assert!(result.unwrap_err().is::<Cancelled>());
        assert_eq!(reported, [0, if stall { 4 } else { 9 }]);
        assert_no_staging(&store);
        assert_eq!(pair(&ready).unwrap().as_ref(), Some(&old));
    }
}

#[test]
fn r04_channel_switch_never_pairs_manifest_with_another_payload_and_retry_works() {
    let (_root, store) = fixture();
    // Equivalent length, wrong hash. With no verified fallback, retry must be requested.
    let check_changed = || {
        check_with(
            &store,
            "current",
            |_| true,
            || {
                Ok(Channel {
                    payload: b"bad bytes",
                    ..channel(&store)
                })
            },
        )
    };
    assert!(check_changed().is_err());
    assert_no_staging(&store);
    assert!(store.ready("current").unwrap().is_none());
    let ready = store.updates.child("Ready").unwrap();
    let old = publish(&ready, 559, b"old bytes");
    assert_eq!(check_changed().unwrap(), Some(old));
    assert_eq!(
        prestart_store(&store, "current", true).unwrap(),
        Startup::WaitForGame
    );
    let new = check_with(&store, "current", |_| true, || Ok(channel(&store))).unwrap();
    assert_eq!(new, Some(release(560, b"new bytes")));
    assert_eq!(pair(&ready).unwrap(), new);
    assert_no_staging(&store);
}

#[test]
fn r04_concurrent_newer_ready_cannot_be_replaced_by_download_in_flight() {
    let (_root, store) = fixture();
    let ready = store.updates.child("Ready").unwrap();
    for n in [560, 561] {
        publish(&ready, 559, b"old bytes");
        let result = check_with(
            &store,
            "current",
            |_| true,
            || {
                Ok(Channel {
                    concurrent_version: Some(n),
                    ..channel(&store)
                })
            },
        )
        .unwrap();
        assert_eq!(result, Some(release(n, b"other transaction")));
        assert_eq!(pair(&ready).unwrap(), result);
        assert_eq!(
            prestart_store(&store, "current", true).unwrap(),
            Startup::WaitForGame
        );
        assert!(store.transaction().unwrap().is_none());
        assert_no_staging(&store);
    }
}

#[test]
fn r04_deferred_install_keeps_explicit_restart_and_confirms_only_matching_bytes() {
    let (_root, store) = fixture();
    let mut tx = transaction(&store);
    tx.phase = Phase::Applying;
    tx.restart = false;
    tx.helper_pid = std::process::id();
    tx.helper_born = process(tx.helper_pid).unwrap().1;
    store.save(&tx).unwrap();
    assert_eq!(
        prestart_store(&store, "current", false).unwrap(),
        Startup::Exit
    );
    assert_eq!(store.updates.bytes(RESTART, 1).unwrap().unwrap(), b"1");
    // The next manual launch after installation on close is the first trial.
    store.updates.remove(RESTART).unwrap();
    apply(&store, &tx).unwrap();
    tx.phase = Phase::AwaitingLaunch;
    tx.helper_pid = 0;
    tx.helper_born = 0;
    store.save(&tx).unwrap();
    assert_eq!(
        prestart_store(&store, &tx.target.commit_sha, false).unwrap(),
        Startup::Continue
    );
    assert_eq!(store.transaction().unwrap().unwrap().phase, Phase::Trying);
    store.root.write_atomic(EXE, b"corrupt").unwrap();
    assert!(confirm_store(&store).is_err());
    assert!(matches_hash(&store.updates, BACKUP, &tx.previous).unwrap());
    store.root.write_atomic(EXE, b"new version").unwrap();
    confirm_store(&store).unwrap();
    assert!(store.transaction().unwrap().is_none());
    assert!(store.updates.read(RESTART).unwrap().is_none());
    assert!(store.updates.read(BACKUP).unwrap().is_none());
}
