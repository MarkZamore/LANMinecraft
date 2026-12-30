use super::*;
use crate::{
    tests::{Sandbox, ctx, world},
    transfer::TransferSession,
};
use std::{io::Write, sync::Arc};

pub(super) fn mods(root: &Path) {
    let dir = root.join("Packs/Pack/mods");
    fs::create_dir_all(&dir).unwrap();
    for (name, entry, contents) in [
        (
            "a",
            "META-INF/neoforge.mods.toml",
            "[[mods]]\nmodId = 'ftbchunks'\nversion = \"2.1\" # ok\n[[dependencies.one]]\nmodId='other'",
        ),
        (
            "b",
            "fabric.mod.json",
            r#"{"id":"xaerominimap","version":"9"}"#,
        ),
    ] {
        let mut z =
            zip::ZipWriter::new(fs::File::create_new(dir.join(format!("{name}.jar"))).unwrap());
        z.start_file(entry, zip::write::SimpleFileOptions::default())
            .unwrap();
        z.write_all(contents.as_bytes()).unwrap();
        drop(z.finish().unwrap());
    }
}
fn text(context: &str, content: &str) -> Snapshot {
    Snapshot {
        provider_id: XAERO.into(),
        format_version: "xaero-waypoints-text-1".into(),
        mod_version: "1".into(),
        world_context_id: context.into(),
        files: vec![SnapshotFile {
            relative_path: "dim/waypoints_home.txt".into(),
            content: content.as_bytes().to_vec(),
        }],
    }
}
#[test]
fn snapshot_order_ignores_mod_version_but_not_content() {
    let mut s = text("-5", "sets:home");
    s.files.push(SnapshotFile {
        relative_path: "waypoints.txt".into(),
        content: b"waypoint:a".to_vec(),
    });
    s.validate().unwrap();
    let digest = s.digest();
    s.files.reverse();
    s.mod_version = "2".into();
    assert_eq!(digest, s.digest());
    s.files[0].content.push(1);
    assert_ne!(digest, s.digest());
    s.files[0].relative_path = "../waypoints.txt".into();
    assert!(s.validate().is_err());
    assert!(text("2", "unknown:0").validate().is_err());
    let mut s = text("2", "sets:x");
    s.files.push(s.files[0].clone());
    assert!(s.validate().is_err());
}
#[test]
fn revisions_are_per_player_and_corruption_blocks_replacement() {
    let root = Sandbox::new();
    let c = ctx(1, "1.20.1");
    let p = c.minecraft_uuid();
    let world = world(&root, &c, "A");
    let a = text("-5", "waypoint:a");
    let b = text("-5", "waypoint:b");
    let (ok, revision, digest) = save_snapshot(&world, &p, "Alice", &a, Some((0, ""))).unwrap();
    assert!(ok);
    assert_eq!(revision, 1);
    assert_eq!(save_snapshot(&world, &p, "Alice", &a, None).unwrap().1, 1);
    assert!(
        !save_snapshot(&world, &p, "Alice", &b, Some((0, "")))
            .unwrap()
            .0
    );
    assert!(
        read_snapshot(&world, &ctx(2, "1.20.1").minecraft_uuid(), XAERO)
            .unwrap()
            .is_none()
    );
    let (ok, revision, _) =
        save_snapshot(&world, &p, "Alice", &b, Some((revision, &digest))).unwrap();
    assert!(ok);
    assert_eq!(revision, 2);
    let manifest = load(&world, false).unwrap();
    let storage = &manifest.players[&p].providers[XAERO].revision_directory;
    atomic(
        &world
            .join(STORE)
            .join(storage)
            .join("dim/waypoints_home.txt"),
        b"waypoint:c",
    )
    .unwrap();
    assert!(save_snapshot(&world, &p, "Alice", &a, None).is_err());
    assert!(manifest_hash(&world, false).is_err());
}
#[test]
fn ftb_and_xaero_discovery_and_restore_while_preserving_unmanaged_files() {
    let root = Sandbox::new();
    let c = ctx(1, "1.20.1");
    let world = world(&root, &c, "A_[B]");
    mods(&root);
    let team = Uuid::new_v4().to_string();
    atomic(
        &world.join("ftbteams/ftbteams.snbt"),
        format!("  id : '{team}'\n").as_bytes(),
    )
    .unwrap();
    atomic(&world.join("xaeromap.txt"), b"id: -10\n").unwrap();
    let mut s = TransferSession::new(root.to_owned(), c.clone());
    let w = world.clone();
    s.hosted_world = Arc::new(move || Some(w.clone()));
    let (wid, announcement) = advertisement(&s).unwrap();
    assert_eq!(wid, read_metadata(&world).unwrap().unwrap().world_id);
    assert_eq!(
        announcement,
        format!("12;ftb-chunks:2.1:{team};xaero-minimap:9:-10")
    );
    let game = root.join("Personal/Instances/Pack");
    let ftb = game.join(format!("local/ftbchunks/data/{team}/dim/waypoints.json"));
    let xaero = game.join("xaero/minimap/A%us%%lb%B%rb%/dim");
    atomic(&ftb, br#"{"waypoints":[]}"#).unwrap();
    atomic(&xaero.join("waypoints.txt"), b"sets:home").unwrap();
    atomic(&xaero.join("backup/waypoints.txt"), b"broken").unwrap();
    atomic(&xaero.join("other.txt"), b"other").unwrap();
    flush_hosted(&s).unwrap();
    assert_eq!(
        read_snapshot(&world, &c.minecraft_uuid(), XAERO)
            .unwrap()
            .unwrap()
            .snapshot
            .files
            .len(),
        1
    );
    fs::remove_file(&ftb).unwrap();
    fs::remove_file(xaero.join("waypoints.txt")).unwrap();
    prepare(&root, &game, std::slice::from_ref(&world), &c).unwrap();
    assert_eq!(fs::read_to_string(&ftb).unwrap(), r#"{"waypoints":[]}"#);
    assert_eq!(
        fs::read_to_string(xaero.join("waypoints.txt")).unwrap(),
        "sets:home"
    );
    assert_eq!(
        fs::read_to_string(xaero.join("other.txt")).unwrap(),
        "other"
    );
}
#[test]
fn xaero_matches_base36_session_segment_and_triages_pending() {
    let root = Sandbox::new();
    let host = SteamId::new(76561198256236531).unwrap();
    let pending = native::addresses(&root, host).unwrap();
    assert_eq!(
        pending,
        [root.join(format!("xaero/minimap/Multiplayer_lanmc-{host}"))]
    );
    for name in [
        "s-kxuogxe7bhv-r1",
        "s-kxuogxe7bhv-r2",
        "s-x-kxuogxe7bhv-r3",
        "s-kxuogxe7bhv1-r4",
    ] {
        fs::create_dir_all(root.join(format!("xaero/minimap/Multiplayer_{name}.steam"))).unwrap()
    }
    let n = native::Native::remote(&root, host, XAERO, "2", "-5").unwrap();
    assert_eq!(n.roots.len(), 2);
    let s = text("-5", "waypoint:home");
    let keep = n.import(&root, &s, &[]).unwrap();
    assert_eq!(keep.len(), 2);
    for path in &keep {
        assert!(path.ends_with("dim/mw$-5_home.txt"))
    }
    assert_eq!(s.digest(), n.export().unwrap().digest());
    let mut empty = s;
    empty.files.clear();
    let mut cleanup = keep.clone();
    cleanup.push("options.txt".into());
    atomic(&root.join("options.txt"), b"private").unwrap();
    n.import(&root, &empty, &cleanup).unwrap();
    assert!(root.join("options.txt").is_file());
    assert!(n.export().unwrap().files.is_empty());
}
