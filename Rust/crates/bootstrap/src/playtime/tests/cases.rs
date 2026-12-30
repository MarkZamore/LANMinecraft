use super::*;
use crate::playtime::fixture::Fixture;
use std::{os::windows::process::CommandExt, process::Stdio, thread, time::Duration};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

fn observer(root: &Path, saved: u64, resume: bool) -> Observer {
    let personal = Dir::root(root).unwrap().personal().unwrap();
    Observer {
        mutex: file_mutex(&personal).unwrap(),
        personal,
        key: "repo-a".into(),
        saved,
        resume,
        written: false,
        revoked: false,
    }
}

#[test]
fn b11_checkpoint_and_resume_keep_fractional_ticks_and_existing_case() {
    let root = Fixture::new();
    let start = timestamp().unwrap();
    let mut first = observer(&root.0, start, false);
    first
        .personal
        .write_atomic(TIME, b"\xef\xbb\xbf{\"Repo-A\":100,\"B\":50}")
        .unwrap();
    first.checkpoint(start).unwrap();
    let stop = start + INTERVAL + TICKS_PER_MS / 2;
    first.checkpoint(stop).unwrap();
    first.checkpoint(stop).unwrap();
    first.checkpoint(stop + TICKS_PER_MS / 2).unwrap();
    drop(first);
    let later = stop + INTERVAL;
    let mut resumed = observer(&root.0, later, true);
    resumed.checkpoint(later).unwrap();
    resumed.checkpoint(later + 120 * TICKS_PER_MS).unwrap();
    let snapshot = read(&root.0).unwrap();
    assert_eq!(snapshot.packs["Repo-A"], 100 + 30_001 + 120);
    assert_eq!(snapshot.packs["B"], 50);
    assert_eq!(snapshot.total, 30_271);
    assert_eq!(snapshot.packs.len(), 2);
}

#[test]
fn b11_catalog_removal_revokes_both_running_and_resumed_observers() {
    let root = Fixture::new();
    let start = timestamp().unwrap();
    let mut first = observer(&root.0, start, false);
    first.checkpoint(start).unwrap();
    assert_eq!(read(&root.0).unwrap().packs["repo-a"], 0);
    first.checkpoint(start + INTERVAL).unwrap();
    prune(&root.0, &["Repo-A".into()]).unwrap();
    assert_eq!(read(&root.0).unwrap().total, 30_000);
    prune(&root.0, &[]).unwrap();
    first.checkpoint(start + 2 * INTERVAL).unwrap();
    assert!(first.revoked);
    let mut resumed = observer(&root.0, start + 2 * INTERVAL, true);
    resumed.checkpoint(start + 3 * INTERVAL).unwrap();
    assert!(resumed.revoked);
    assert!(read(&root.0).unwrap().packs.is_empty());
    let backup = first
        .personal
        .child("Backups")
        .unwrap()
        .bytes("time-before-prune.json", LIMIT)
        .unwrap()
        .unwrap();
    assert_eq!(Snapshot::parse(&backup).unwrap().get("Repo-A"), 30_000);
}

#[test]
fn b11_retry_does_not_lose_elapsed_time_or_overwrite_invalid_counters() {
    let root = Fixture::new();
    let start = timestamp().unwrap();
    let mut state = observer(&root.0, start, false);
    let stop = start + INTERVAL;
    for bad in [b"broken".as_slice(), br#"{"Other":9223372036854775807}"#] {
        state.personal.write_atomic(TIME, bad).unwrap();
        assert!(state.checkpoint(stop).is_err());
        assert_eq!(state.saved, start);
        assert_eq!(state.personal.bytes(TIME, LIMIT).unwrap().unwrap(), bad);
    }
    state.personal.write_atomic(TIME, b"{}").unwrap();
    state.checkpoint(stop + INTERVAL).unwrap();
    assert_eq!(read(&root.0).unwrap().total, 60_000);
    assert!(state.checkpoint(stop).is_err());
    assert_eq!(state.saved, stop + INTERVAL);
}

#[test]
fn b11_observer_binds_pid_birth_and_rejects_duplicate_then_flushes_on_exit() {
    // The controlled child is only a timed process handle. No game or launcher startup.
    const CHILD: &str = "LANMINECRAFT_UNIT_PLAYTIME_CHILD";
    if env::var_os(CHILD).is_some() {
        thread::sleep(Duration::from_millis(750));
        return;
    }
    let root = Fixture::new();
    let now = timestamp().unwrap();
    let mut game = Command::new(env::current_exe().unwrap())
        .args(["--exact", "playtime::tests::cases::b11_observer_binds_pid_birth_and_rejects_duplicate_then_flushes_on_exit"])
        .env(CHILD, "1")
        .current_dir(&root.0)
        .creation_flags(CREATE_NO_WINDOW)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let pid = game.id();
    let birth = process(pid).unwrap().1;
    let start = now.saturating_sub(INTERVAL);
    let mut args = [
        pid.to_string(),
        (birth + 1).to_string(),
        start.to_string(),
        "Repo-A".into(),
    ];
    assert_eq!(track(&root.0, &args).unwrap(), 1168);
    args[1] = birth.to_string();
    let mutex = Mutex::new(&format!(r"Local\LANMinecraft.Playtime.Game.{pid}.{birth}")).unwrap();
    let guard = mutex.lock(0).unwrap().unwrap();
    let second = thread::scope(|scope| scope.spawn(|| track(&root.0, &args)).join().unwrap());
    assert_eq!(second.unwrap(), 183);
    drop(guard);
    assert!(!root.0.join("Minecraft").exists());
    assert_eq!(track(&root.0, &args).unwrap(), 0);
    assert!(game.wait().unwrap().success());
    let elapsed = (timestamp().unwrap() - start) / TICKS_PER_MS;
    let snapshot = read(&root.0).unwrap();
    assert!(snapshot.total >= (now - start) / TICKS_PER_MS + 500 && snapshot.total <= elapsed);
    assert_eq!(snapshot.packs["Repo-A"], snapshot.total);
}
