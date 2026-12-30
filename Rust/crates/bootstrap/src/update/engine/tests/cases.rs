use super::*;
use crate::playtime::fixture::Fixture;
use serde_json::json;

fn fixture() -> (Fixture, Store) {
    let root = Fixture::new();
    let store = Store::open(&root.0, EXE).unwrap();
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
    payload: &'static [u8],
    stall: bool,
    concurrent_version: Option<u32>,
}
impl Source for Channel<'_> {
    async fn manifest(&self, _: &AtomicBool) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&release(560, b"new bytes"))?)
    }
    async fn download(
        &self,
        manifest: &Manifest,
        destination: &Path,
        _: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> Result<()> {
        assert_eq!(*manifest, release(560, b"new bytes"));
        fs::write(destination, self.payload)?;
        progress(self.payload.len() as u64);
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
        payload: b"new bytes",
        stall: false,
        concurrent_version: None,
    }
}
fn assert_no_staging(store: &Store) {
    assert!(fs::read_dir(&store.updates.path).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".ready-")
    }));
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
