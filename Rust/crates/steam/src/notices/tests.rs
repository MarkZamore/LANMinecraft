use super::*;
use crate::{Presence, tests::Fixture};
fn friend() -> Peer {
    Peer {
        id: SteamId::new(76561198000000001).unwrap(),
        persona: "Kazak".into(),
        presence: Presence {
            player_name: "Kazak".into(),
            ..Default::default()
        },
        outside: false,
    }
}

#[test]
fn no_noise_on_open_or_late_initial_read_of_running_game() {
    let mut a = Arrivals::default();
    let now = Instant::now();
    let mut p = friend();
    assert!(a.observe(&[p.clone()], now, str::to_owned).is_empty());
    p.id = SteamId::new(76561198000000002).unwrap();
    p.presence.state = "ingame".into();
    p.presence.pack_name = "Build B".into();
    assert!(a.observe(&[p.clone()], now, str::to_owned).is_empty());
    p.presence.pack_name = "Build C".into();
    assert_eq!(
        a.observe(&[p], now, |_| "Каталог".into())[0].body,
        "Зашёл в Каталог"
    );
}

#[test]
fn unknown_outside_idle_and_started_are_distinct() {
    let mut a = Arrivals::default();
    let now = Instant::now();
    let mut p = friend();
    a.observe(&[], now, str::to_owned);
    p.outside = true;
    assert!(a.observe(&[p.clone()], now, str::to_owned).is_empty());
    p.outside = false;
    p.presence.protocol_version = 0;
    assert!(a.observe(&[p.clone()], now, str::to_owned).is_empty());
    p.presence.protocol_version = 12;
    p.presence.pack_name = "Сборка".into();
    assert_eq!(
        a.observe(&[p.clone()], now, str::to_owned),
        [Notice {
            title: "Kazak".into(),
            body: "Зашёл в LANMinecraft".into()
        }]
    );
    assert!(a.observe(&[p.clone()], now, str::to_owned).is_empty());
    p.presence.state = "hosting".into();
    assert_eq!(
        a.observe(&[p.clone()], now, str::to_owned)[0].body,
        "Зашёл в Сборка"
    );
    p.presence.pack_name = "СБОРКА".into();
    a.observe(&[], now, str::to_owned);
    assert!(
        a.observe(&[p.clone()], now + Duration::from_secs(181), str::to_owned)
            .is_empty()
    );
    p.presence.state = "idle".into();
    a.observe(&[p.clone()], now, str::to_owned);
    p.presence.state = "ingame".into();
    assert_eq!(
        a.observe(&[p.clone()], now, str::to_owned)[0].body,
        "Зашёл в СБОРКА"
    );
    a.observe(&[], now, str::to_owned);
    assert_eq!(
        a.observe(&[p], now + COOLDOWN, str::to_owned)[0].body,
        "Зашёл в LANMinecraft"
    );
}

#[test]
fn rejects_unknown_or_stale_renderer_and_nonmatching_process() {
    let valid = "fontMode=roboto-v1\nbackend=lwjgl3\npid=34\ntimestampUnixMs=2000\n";
    for backend in ["lwjgl3", "lwjgl2", "sdl3"] {
        assert!(ready(&valid.replace("lwjgl3", backend), 34, 4000));
    }
    assert!(!ready(valid, 35, 2000));
    assert!(!ready(valid, 34, 1999));
    assert!(!ready(valid, 34, 4001));
    for changed in [
        valid.replace("lwjgl3", "glfw"),
        valid.replace("roboto-v1", "fallback"),
        format!("{valid}error=failed"),
        format!("{valid}pid=34"),
    ] {
        assert!(!ready(&changed, 34, 2000));
    }
}

#[test]
fn snapshot_limits_match_java_and_escape_properties() {
    let mut queue = Queue::default();
    for i in 0..4 {
        queue.push(
            Notice {
                title: format!("{i}{}🙂", "A".repeat(158)),
                body: " #!\\\t=:\r\nЕ".into(),
            },
            i,
            1.5,
        );
    }
    let text = queue.snapshot();
    assert!(text.starts_with("count=3\ndpiScale=1.5\n0.title=1A"));
    assert!(!text.contains('🙂'));
    assert!(text.contains(r"0.body=\ \#\!\\\t\=\:\r\nЕ"));
    queue.push(
        Notice {
            title: "".into(),
            body: "".into(),
        },
        7003,
        2.0,
    );
    assert_eq!(queue.notices.len(), 1);
}

#[test]
fn prepare_resume_reject_reused_pid_refresh_and_leave_fullscreen() {
    let mut root = Fixture::new();
    let relative = Path::new(SESSIONS).join(uuid::Uuid::new_v4().simple().to_string());
    let dir = root.0.join(&relative);
    for n in [
        "session.json",
        "heartbeat.properties",
        "Roboto-Regular.ttf",
        "Roboto-SemiBold.ttf",
        "style.properties",
        "notices.properties",
    ] {
        root.1.push(relative.join(n));
    }
    root.1.extend(
        relative
            .ancestors()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_owned),
    );
    fs::create_dir_all(&dir).unwrap();
    prepare(&dir).unwrap();
    assert!(prepare(&dir).is_err());
    let current = std::process::id();
    let start = windows::started(current).unwrap();
    let session = Session {
        process_id: current,
        started_utc_ticks: start,
    };
    let metadata = serde_json::json!({"ProcessId":current,"StartedUtcTicks":start});
    publish(&dir, "session.json", metadata.to_string().as_bytes()).unwrap();
    publish(
        &dir,
        "heartbeat.properties",
        format!("fontMode=roboto-v1\nbackend=lwjgl2\npid={current}\ntimestampUnixMs=2000\n")
            .as_bytes(),
    )
    .unwrap();
    publish(&dir, "notices.properties", b"count=3\n").unwrap();
    let mut n = Notices::new(&root.0);
    // Drive foreground and time explicitly, without looking at the user's desktop.
    n.watcher.stop.store(true, Ordering::Release);
    n.worker.as_ref().unwrap().thread().unpark();
    n.worker.take().unwrap().join().unwrap();
    n.worker = Some(thread::spawn(|| {}));
    let text = || fs::read_to_string(dir.join("notices.properties")).unwrap();
    assert!(text().starts_with("count=0"));
    let notice = Notice {
        title: "Иван".into(),
        body: "Зашёл в LANMinecraft".into(),
    };
    let mut display = Display {
        session,
        scale: 1.25,
    };
    display.session.started_utc_ticks += 1;
    assert!(!n.deliver(&notice, display, 2000));
    display.session = session;
    let heartbeat = |backend: &str, pid: u32, timestamp: i64| {
        format!("fontMode=roboto-v1\nbackend={backend}\npid={pid}\ntimestampUnixMs={timestamp}\n")
    };
    let publish_heartbeat = |value: &str| {
        publish(&dir, "heartbeat.properties", value.as_bytes()).unwrap();
    };
    std::fs::remove_file(dir.join("heartbeat.properties")).unwrap();
    assert!(!n.deliver(&notice, display, 2000));
    for invalid in [
        heartbeat("unknown", current, 2000),
        heartbeat("lwjgl2", current + 1, 2000),
        heartbeat("lwjgl3", current, 2002),
        heartbeat("sdl3", current, 0),
        heartbeat("lwjgl2", current, 2000) + "error=renderer unavailable\n",
    ] {
        publish_heartbeat(&invalid);
        assert!(!n.deliver(&notice, display, 2001));
        assert!(text().starts_with("count=0"));
    }
    for (i, backend) in ["lwjgl2", "lwjgl3", "sdl3"].into_iter().enumerate() {
        publish_heartbeat(&heartbeat(backend, current, 2000));
        assert!(n.deliver(&notice, display, 2000));
        assert!(text().starts_with(&format!("count={}", i + 1)));
    }
    publish_heartbeat(&heartbeat("unknown", current, 2000));
    assert!(!n.deliver(&notice, display, 2000));
    publish_heartbeat(&heartbeat("sdl3", current, 2000));
    assert!(text().contains("dpiScale=1.25"));
    display.scale = 2.0;
    n.watcher.tick(Some(display), 2400);
    assert!(text().contains("dpiScale=2"));
    n.watcher.tick(None, 2450);
    assert!(text().starts_with("count=0"));
}
