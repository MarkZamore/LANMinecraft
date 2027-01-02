use super::*;
use crate::tests::{Sandbox, ctx, world};
use std::net::{TcpListener, TcpStream};

fn handover(
    sender: &TransferSession,
    recipient: &TransferSession,
    source: &Path,
) -> io::Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    let (mut server, _) = listener.accept()?;
    for stream in [&client, &server] {
        stream.set_read_timeout(Some(Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        stream.set_nodelay(true)?;
    }
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let h: Header = read_json(&mut server)?;
            receive_connected(
                &mut server,
                sender.context.steam_id,
                "Alice",
                h,
                recipient,
                |_| Ok(()),
                |_, _| {},
            )
        });
        let send = send_connected(&mut client, source, sender);
        drop(client);
        let recv = worker.join().unwrap();
        send.and(recv)
    })
}
#[test]
fn transfer_across_local_socket_restores_sender_profile_on_return() {
    for version in ["1.6.4", "1.20.1", "26.3"] {
        let a = Sandbox::new();
        let b = Sandbox::new();
        let mut alice = TransferSession::new(a.to_owned(), ctx(1, version));
        let mut bob = TransferSession::new(b.to_owned(), ctx(2, version));
        alice.confirm = Arc::new(|_, _, _| true);
        bob.confirm = Arc::new(|_, persona, name| persona == "Alice" && name == "Мир");
        let src = world(&a, &alice.context, "Мир");
        atomic(&src.join("session.lock"), b"closed").unwrap();
        atomic(&src.join("region/r.-1.1.mca"), b"opaque").unwrap();
        let other = world(&b, &bob.context, "Мир");
        let prior = hash(&other.join(METADATA)).unwrap();
        handover(&alice, &bob, &src).unwrap();
        assert!(!src.exists());
        assert_eq!(alice.completed_world(), Some(("Pack/Мир".into(), false)));
        assert_eq!(bob.completed_world(), Some(("Pack/Мир (2)".into(), true)));
        assert_eq!(hash(&other.join(METADATA)).unwrap(), prior);
        let dst = other.with_file_name("Мир (2)");
        let m = read_metadata(&dst).unwrap().unwrap();
        assert_eq!(m.owner_identity_id, alice.context.minecraft_uuid());
        assert_eq!(m.current_holder_identity_id, bob.context.minecraft_uuid());
        assert!(m.last_successful_transfer_utc.is_some());
        assert!(!dst.join("session.lock").exists());
        assert_eq!(fs::read(dst.join("region/r.-1.1.mca")).unwrap(), b"opaque");
        validate_manifest(&dst).unwrap();
        handover(&bob, &alice, &dst).unwrap();
        assert!(!dst.exists());
        let returned = src.with_file_name("Мир (2)");
        validate_manifest(&returned).unwrap();
        if version != "1.6.4" {
            assert_eq!(
                read_level_player_uuid(&returned)
                    .unwrap()
                    .unwrap()
                    .to_string(),
                alice.context.minecraft_uuid()
            );
        }
    }
}
#[test]
fn decline_or_identity_mismatch_keeps_source() {
    let a = Sandbox::new();
    let b = Sandbox::new();
    let alice = TransferSession::new(a.to_owned(), ctx(1, "1.12.2"));
    let bob = TransferSession::new(b.to_owned(), ctx(2, "1.12.2"));
    let src = world(&a, &alice.context, "Мир");
    let prior = hash(&src.join("level.dat")).unwrap();
    assert!(handover(&alice, &bob, &src).is_err());
    assert_eq!(hash(&src.join("level.dat")).unwrap(), prior);
    assert!(!b.join("Worlds").exists());
    let mut h = Header::new(&alice.context, "Probe", "", "");
    assert!(h.authenticate(bob.context.steam_id).is_err());
    h.sender_steam_id64 = bob.context.steam_id.to_string();
    assert!(h.authenticate(bob.context.steam_id).is_err());
}
#[test]
fn sender_journal_never_overwrites_and_keeps_uncertain_commit() {
    let a = Sandbox::new();
    let c = ctx(1, "1.12.2");
    let source = world(&a, &c, "A");
    let id = Uuid::new_v4().simple().to_string();
    let (mut j, d) = Journal::start(&a, &id, Some(&source)).unwrap();
    fs::create_dir(d.join("escrow")).unwrap();
    rename_new(&source, &j.escrow_path).unwrap();
    j.state(&d, "Escrowed").unwrap();
    fs::create_dir(&source).unwrap();
    assert!(recover(&a).is_err());
    assert!(j.escrow_path.is_dir());
    fs::remove_dir(&source).unwrap();
    recover(&a).unwrap();
    assert!(source.join("level.dat").is_file());
    let (mut j, d) = Journal::start(&a, &id, Some(&source)).unwrap();
    fs::create_dir(d.join("escrow")).unwrap();
    rename_new(&source, &j.escrow_path).unwrap();
    j.state(&d, "CommitSent").unwrap();
    for _ in 0..2 {
        recover(&a).unwrap();
    }
    assert!(j.escrow_path.join("level.dat").is_file());
    assert!(d.join("escrow/ЧТО-ЭТО-ЗА-ПАПКА.txt").is_file());
    assert!(!source.exists());
}
#[test]
fn archive_rejects_traversal_windows_aliases_and_duplicate_names() {
    for name in [
        "../out",
        "Pack/../evil",
        "NUL.txt",
        "level.dat:evil",
        "D:/dir",
        "Level.Dat",
    ] {
        let dir = Sandbox::new();
        let file = dir.join("world.zip");
        let mut z = zip::ZipWriter::new(File::create_new(&file).unwrap());
        for entry in ["level.dat", name] {
            z.start_file(entry, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"test").unwrap();
        }
        drop(z.finish().unwrap());
        let dest = dir.join("output");
        assert!(
            archive::extract(&file, &dest, &mut |_, _| Ok(())).is_err(),
            "{name}"
        );
        assert!(!dest.exists());
    }
}

/// Set LM_COMPARE_558=1 for the independent .NET reference pass. The fixture
/// round-trip itself also runs on clean machines without a managed build.
#[test]
fn round_trip_fixture_across_all_world_formats() {
    for version in ["1.6.4", "1.20.1", "26.3"] {
        let root = Sandbox::new();
        let c = ctx(1, version);
        let world = world(&root, &c, "Мир с пробелом 🧭");
        let game = root.join("игра");
        prepare_launch(&root, &game, &c).unwrap();
        let payload = waypoints::Snapshot {
            provider_id: waypoints::XAERO.into(),
            format_version: "xaero-waypoints-text-1".into(),
            mod_version: "1.0".into(),
            world_context_id: "-30".into(),
            files: vec![waypoints::SnapshotFile {
                relative_path: "dim/waypoints.txt".into(),
                content: "waypoint:дом".as_bytes().to_vec(),
            }],
        };
        waypoints::save_snapshot(
            &world,
            &c.minecraft_uuid(),
            &c.identity_name,
            &payload,
            None,
        )
        .unwrap();
        fs::create_dir_all(world.join("карты/пусто")).unwrap();
        let zip = root.join("world.zip");
        let dest = root.join("copy");
        let digest = archive::hash_tree(&world, Some(&zip), &mut |_, _| Ok(())).unwrap();
        archive::extract(&zip, &dest, &mut |_, _| Ok(())).unwrap();
        assert!(dest.join("карты/пусто").is_dir());
        assert_eq!(
            archive::hash_tree(&dest, None, &mut |_, _| Ok(())).unwrap(),
            digest
        );
        let original = crate::nbt::Nbt::read(&dest.join("level.dat")).unwrap();
        if std::env::var_os("LM_COMPARE_558").is_some_and(|s| s == "1") {
            let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
                .ancestors()
                .nth(3)
                .unwrap();
            let dll = repo.join("Program/bin/Release/net10.0-windows/win-x64/LANMinecraft.dll");
            let result = std::process::Command::new("pwsh")
                .args(["-NoProfile", "-NonInteractive", "-File"])
                .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/Compare-558.ps1"))
                .arg(&dll)
                .arg(&dest)
                .arg(&digest)
                .arg(c.minecraft_uuid())
                .env("TEMP", root.as_os_str())
                .env("TMP", root.as_os_str())
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && out.contains("PASS"),
                "{out} {}",
                String::from_utf8_lossy(&result.stderr)
            );
            let unpacked = root.join("received-rust");
            archive::extract(&root.join("sent-558.zip"), &unpacked, &mut |_, _| Ok(())).unwrap();
            assert!(unpacked.join("карты/пусто").is_dir());
            assert_eq!(
                archive::hash_tree(&unpacked, None, &mut |_, _| Ok(())).unwrap(),
                digest
            );
            println!("{version} {out}");
        }
        assert_eq!(
            crate::nbt::Nbt::read(&dest.join("level.dat")).unwrap(),
            original
        );
        validate_manifest(&dest).unwrap();
        let points = waypoints::read_snapshot(&dest, &c.minecraft_uuid(), waypoints::XAERO)
            .unwrap()
            .unwrap();
        assert_eq!(points.sha256, payload.digest());
        assert_eq!(
            read_metadata(&dest).unwrap().unwrap().minecraft_version,
            version
        );
    }
}

#[test]
fn late_edit_during_transfer_prevents_escrow_and_recipient_install() {
    let a = Sandbox::new();
    let b = Sandbox::new();
    let mut alice = TransferSession::new(a.to_owned(), ctx(1, "1.20.1"));
    let mut bob = TransferSession::new(b.to_owned(), ctx(2, "1.20.1"));
    bob.confirm = Arc::new(|_, _, _| true);
    let src = world(&a, &alice.context, "Мир");
    let changed = src.join("region/new.dat");
    alice.progress = Arc::new(move |label, _, _| {
        if label == "Отправка мира" {
            atomic(&changed, b"new").unwrap()
        }
    });
    assert!(handover(&alice, &bob, &src).is_err());
    assert_eq!(fs::read(src.join("region/new.dat")).unwrap(), b"new");
    assert!(saves::enumerate(&b).unwrap().is_empty());
    assert!(alice.completed_world().is_none() && bob.completed_world().is_none());
}
#[test]
fn portable_move_rebases_only_an_escrow_inside_its_transaction() {
    let a = Sandbox::new();
    let old = a.join("старый путь");
    let c = ctx(1, "1.12.2");
    let source = world(&old, &c, "A");
    let id = Uuid::new_v4().simple().to_string();
    let (mut j, d) = Journal::start(&old, &id, Some(&source)).unwrap();
    fs::create_dir(d.join("escrow")).unwrap();
    rename_new(&source, &j.escrow_path).unwrap();
    j.state(&d, "Escrowed").unwrap();
    let new = a.join("новый путь");
    rename_new(&old, &new).unwrap();
    recover(&new).unwrap();
    assert!(new.join("Worlds/Pack/A/level.dat").is_file());
    assert!(!old.exists());
}
#[test]
fn receiver_preserves_ambiguous_staging_and_skips_active_handover() {
    let a = Sandbox::new();
    let id = Uuid::new_v4().simple().to_string();
    let (mut j, d) = Journal::start(&a, &id, None).unwrap();
    let staged = d.join("staging-world");
    atomic(&staged.join("level.dat"), b"from peer").unwrap();
    let lock = journal::acquire(&a).unwrap();
    assert!(recover(&a).is_err());
    assert!(staged.join("level.dat").is_file());
    drop(lock);
    j.installed_world_path = world(&a, &ctx(1, "1.20.1"), "A");
    let hash_before = hash(&j.installed_world_path.join("level.dat")).unwrap();
    j.state(&d, "CommitReceived").unwrap();
    recover(&a).unwrap();
    assert_eq!(fs::read(staged.join("level.dat")).unwrap(), b"from peer");
    assert_eq!(
        hash(&j.installed_world_path.join("level.dat")).unwrap(),
        hash_before
    );
    j.installed_world_path = a.join("Worlds/Pack/A (2)");
    rename_new(&staged, &j.installed_world_path).unwrap();
    j.state(&d, "Installed").unwrap();
    recover(&a).unwrap();
    assert_eq!(
        fs::read(j.installed_world_path.join("level.dat")).unwrap(),
        b"from peer"
    );
    assert!(!d.exists());
}
#[test]
fn cancelled_or_corrupt_protocol_stops_before_accepting_unconfirmed_data() {
    let root = Sandbox::new();
    let s = TransferSession::new(root.to_owned(), ctx(1, "26.2"));
    let id = Uuid::new_v4().simple().to_string();
    let mut h = Header::new(&s.context, "Transfer", &id, "world");
    h.world_sha256 = "a".repeat(64);
    h.player_manifest_sha256 = "b".repeat(64);
    h.waypoint_manifest_sha256 = "c".repeat(64);
    let mut ack = Ack::make(&h, "Ready", true, "ready");
    ack.world_sha256 = "d".repeat(64);
    assert!(ack.validate(&h, "Ready").is_err());
    let mut control = Frame::new(&id, "Control");
    control.command = "Commit".into();
    let mut stream = Vec::new();
    write_json(&mut stream, &Frame::new(&id, "Progress")).unwrap();
    write_json(&mut stream, &control).unwrap();
    let read: Frame = next_frame(&mut &stream[..], &s, &id).unwrap();
    assert_eq!(read.command, "Commit");
    assert!(next_frame::<Frame>(&mut &stream[..], &s, "other").is_err());
    let op = s.begin().unwrap();
    assert!(s.begin().is_err());
    s.cancel();
    assert!(next_frame::<Frame>(&mut &stream[..], &s, &id).is_err());
    drop(op);
    assert!(!s.is_busy());
    assert!(archive::enough_space(&root, u64::MAX, 0).is_err());
}

#[test]
fn socket_disconnects_restore_before_commit_and_quarantine_after_commit() {
    for cut in ["prepare", "transfer", "ready", "commit"] {
        let a = Sandbox::new();
        let alice = TransferSession::new(a.to_owned(), ctx(1, "1.20.1"));
        let src = world(&a, &alice.context, "A");
        let original = hash(&src.join("level.dat")).unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        for stream in [&client, &peer] {
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            stream.set_nodelay(true).unwrap();
        }
        let worker = std::thread::spawn(move || {
            let opening: Header = read_json(&mut peer).unwrap();
            let id = &opening.transfer_id;
            if cut == "prepare" {
                return opening.transfer_id;
            }
            write_json(
                &mut peer,
                &Ack::make(&opening, "Preparing", true, "accepted"),
            )
            .unwrap();
            let h = loop {
                let header: Header = read_json(&mut peer).unwrap();
                if header.message_type != "Progress" {
                    break header;
                }
            };
            assert_eq!(h.transfer_id, *id);
            assert_eq!(h.message_type, "Transfer");
            if cut == "transfer" {
                return opening.transfer_id;
            }
            let mut bytes = (&mut peer).take(h.size);
            assert_eq!(io::copy(&mut bytes, &mut io::sink()).unwrap(), h.size);
            let mut ack = Ack::make(&h, "Ready", true, "ready");
            if cut == "ready" {
                ack.player_manifest_sha256.clear()
            }
            write_json(&mut peer, &ack).unwrap();
            if cut == "commit" {
                let frame = loop {
                    let frame: Frame = read_json(&mut peer).unwrap();
                    if frame.message_type != "Progress" {
                        break frame;
                    }
                };
                assert!(frame.valid(id));
                assert_eq!(frame.command, "Commit")
            }
            opening.transfer_id
        });
        assert!(send_connected(&mut client, &src, &alice).is_err());
        drop(client);
        let id = worker.join().unwrap();
        let folder = a.join("Personal/Transfers").join(&id);
        recover(&a).unwrap();
        if cut == "commit" {
            assert!(!src.exists());
            assert_eq!(hash(&folder.join("escrow/A/level.dat")).unwrap(), original);
            assert!(folder.join("escrow/ЧТО-ЭТО-ЗА-ПАПКА.txt").is_file());
        } else {
            assert_eq!(hash(&src.join("level.dat")).unwrap(), original);
            assert!(!folder.exists())
        }
    }
}

#[test]
fn legacy_forward_before_first_launch_keeps_both_proven_characters() {
    use crate::nbt::{Nbt, Tag};
    let a = Sandbox::new();
    let b = Sandbox::new();
    let c = Sandbox::new();
    let mut sender = TransferSession::new(a.to_owned(), ctx(1, "1.6.4"));
    let mut second = TransferSession::new(b.to_owned(), ctx(2, "1.6.4"));
    let mut third = TransferSession::new(c.to_owned(), ctx(3, "1.6.4"));
    for session in [&mut sender, &mut second, &mut third] {
        session.confirm = Arc::new(|_, _, _| true)
    }
    let src = world(&a, &sender.context, "A");
    let first = Nbt::read(&src.join("level.dat")).unwrap();
    let mut other = Nbt::default();
    other
        .root
        .set("XpLevel", Tag::Value(3, 42i32.to_be_bytes().to_vec()));
    let file = format!(
        "players/{}.dat",
        lm_steam::legacy_name(second.context.steam_id)
    );
    atomic(&src.join(&file), &other.encode().unwrap()).unwrap();
    handover(&sender, &second, &src).unwrap();
    let mid = b.join("Worlds/Pack/A");
    assert_eq!(
        Nbt::read(&mid.join("level.dat"))
            .unwrap()
            .root
            .group("Data")
            .unwrap()
            .unwrap()
            .group("Player")
            .unwrap(),
        Some(&other.root)
    );
    handover(&second, &third, &mid).unwrap();
    let dst = c.join("Worlds/Pack/A");
    assert!(
        Nbt::read(&dst.join("level.dat"))
            .unwrap()
            .root
            .group("Data")
            .unwrap()
            .unwrap()
            .group("Player")
            .unwrap()
            .is_none()
    );
    assert_eq!(Nbt::read(&dst.join(&file)).unwrap(), other);
    handover(&third, &sender, &dst).unwrap();
    assert_eq!(Nbt::read(&src.join("level.dat")).unwrap(), first);
    assert_eq!(Nbt::read(&src.join(&file)).unwrap(), other);
}

#[test]
fn prepare_timeout_releases_gate_and_removes_uncommitted_transaction() {
    // Fail at the read after Preparing, without a wall-clock sleep or a Steam client.
    #[derive(Default)]
    struct SilentPeer(Vec<u8>);
    impl Read for SilentPeer {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::TimedOut.into())
        }
    }
    impl Write for SilentPeer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl lm_steam::file::FileIo for SilentPeer {}

    let root = Sandbox::new();
    let mut session = TransferSession::new(root.to_owned(), ctx(2, "1.20.1"));
    session.confirm = Arc::new(|_, _, _| true);
    let sender = ctx(1, "1.20.1");
    let id = Uuid::new_v4().simple().to_string();
    let mut stream = SilentPeer::default();
    let error = receive_connected(
        &mut stream,
        sender.steam_id,
        "Alice",
        Header::new(&sender, "Prepare", &id, "Мир"),
        &session,
        |_| Ok(()),
        |_, _| {},
    )
    .unwrap_err();
    let ack: Ack = read_json(&mut &stream.0[..]).unwrap();
    assert!(ack.ok && ack.transfer_id == id && ack.stage == "Preparing");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert!(!session.is_busy());
    assert!(session.completed_world().is_none());
    assert!(!root.join("Personal/Transfers").join(id).exists());
    assert!(session.begin().is_ok());
    assert!(journal::acquire(&root).is_ok());
}

#[test]
fn zip_budgets_overflow_and_short_declarations_do_not_expand_to_full_data() {
    let root = Sandbox::new();
    let limit = i64::MAX as u64;
    for (archive_bytes, extracted) in [(limit, 0), (limit / 2 + 1, 0), (1024, limit), (u64::MAX, 1)]
    {
        assert_eq!(
            archive::enough_space(&root, archive_bytes, extracted)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }
    let path = root.join("world.zip");
    let mut writer = zip::ZipWriter::new(File::create_new(&path).unwrap());
    writer
        .start_file(
            "level.dat",
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
    writer.write_all(&[42; 64 * 1024]).unwrap();
    drop(writer.finish().unwrap());
    let mut bytes = fs::read(&path).unwrap();
    let directory = bytes.windows(4).rposition(|v| v == b"PK\x01\x02").unwrap();
    for offset in [22, directory + 24] {
        bytes[offset..offset + 4].copy_from_slice(&8u32.to_le_bytes());
    }
    fs::write(&path, bytes).unwrap();
    let dest = root.join("stage");
    assert!(archive::extract(&path, &dest, &mut |_, _| Ok(())).is_err());
    if let Ok(m) = fs::metadata(dest.join("level.dat")) {
        assert!(m.len() <= 8);
    }
}
