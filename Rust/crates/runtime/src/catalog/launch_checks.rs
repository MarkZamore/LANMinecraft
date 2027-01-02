//! The pinned installer and process builder use synthetic local archives only.
use super::*;
use crate::{LaunchRequest, arguments, game::Profile, identity::Hooks, java};
use std::io::{Cursor, Write};
use zip::{ZipWriter, write::SimpleFileOptions};

fn fixture() -> Result<(OwnedPath, LaunchRequest)> {
    let exe = std::env::current_exe()?;
    let root = OwnedPath::directory(exe.parent().unwrap(), "java-check")?;
    let mc = root.0.join("Minecraft");
    let pack = mc.join("Packs/Test");
    fs::create_dir_all(&pack)?;
    let mut request = LaunchRequest::new(
        &mc,
        &pack,
        mc.join("Personal/Instances/Test"),
        "Player",
        "12345678-1234-4234-8234-123456789012",
        0,
        4,
    );
    request.offline = true;
    Ok((root, request))
}
fn context(request: &LaunchRequest) -> Result<Preparation<'_>> {
    let launcher = request.minecraft.join("Launcher");
    Ok(Preparation {
        request,
        http: lm_io::Http::new()?,
        progress: &|_| {},
        desc: Descriptor::parse(
            &json!({"schemaVersion":1,"minecraftVersion":"1.20.1","loader":{"type":"vanilla"}}),
        )?,
        runtime: launcher.join("Runtimes/Test"),
        shared: launcher.join("Shared"),
        launcher,
    })
}
fn components() -> Components {
    Components {
        major: 17,
        java: Value::Null,
        installer_uses_game_java: false,
        files: BTreeMap::new(),
        catalog_sha: String::new(),
        revision: String::new(),
        transport_fingerprint: String::new(),
        transport_version: None,
        hashes: vec![],
        selection: PathBuf::new(),
        snapshot: Value::Null,
        _leases: vec![],
    }
}
fn archive(ctx: &Preparation<'_>, extra: Option<&str>) -> Result<(PathBuf, Components)> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for name in [
        "jdk/bin/java.exe",
        "jdk/bin/javaw.exe",
        "jdk/lib/modules",
        "jdk/release",
    ]
    .into_iter()
    .chain(extra)
    {
        zip.start_file(name, SimpleFileOptions::default())?;
        zip.write_all(if name == "jdk/release" {
            b"JAVA_VERSION=\"17.0.10\"\n"
        } else {
            b"test"
        })?;
    }
    let bytes = zip.finish()?.into_inner();
    let path = ctx
        .launcher
        .join("ManagedComponents/java-runtime/java17/java.zip");
    write_atomic(&path, &bytes)?;
    let mut c = components();
    c.java = json!({"runtimeId":"java17","archiveSha256":sha256(&bytes),"archiveFileName":"java.zip",
        "archiveRootPrefix":"jdk/","installDirectoryName":"jdk-17.0.10","majorVersion":17,
        "javaVersion":"17.0.10","archiveSizeBytes":bytes.len(),"requiredFreeSpaceBytes":65536,"downloadUris":[]});
    Ok((path, c))
}
#[tokio::test]
async fn java_offline_repair_rename_and_unknown_ownership() -> Result<()> {
    let (_root, req) = fixture()?;
    let ctx = context(&req)?;
    let (cache, c) = archive(&ctx, None)?;
    let dest = java::ensure(&ctx, &c).await?;
    assert_eq!(fs::read(dest.join("bin/java.exe"))?, b"test");
    assert!(!dest.join("jdk").exists());
    fs::remove_file(dest.join("bin/javaw.exe"))?;
    assert_eq!(java::ensure(&ctx, &c).await?, dest);
    assert_eq!(fs::read(dest.join("bin/javaw.exe"))?, b"test");
    let old = dest.with_file_name("java-17");
    fs::rename(&dest, &old)?;
    fs::remove_file(&cache)?;
    assert_eq!(java::ensure(&ctx, &c).await?, dest);
    assert!(!old.exists() && !cache.exists());
    fs::remove_file(dest.join(".portable-java.json"))?;
    fs::write(dest.join("keep.txt"), b"personal")?;
    let (_, c) = archive(&ctx, None)?;
    assert!(java::ensure(&ctx, &c).await.is_err());
    assert_eq!(fs::read(dest.join("keep.txt"))?, b"personal");
    assert!(!dest.join(".portable-java.json").exists());
    Ok(())
}
#[tokio::test]
async fn java_refuses_bad_digest_archive_escape_and_overflow_before_publication() -> Result<()> {
    let (_root, req) = fixture()?;
    let ctx = context(&req)?;
    let installs = ctx.launcher.join("JavaRuntimes/runtime/windows-x64");
    let (path, c) = archive(&ctx, None)?;
    let mut bytes = fs::read(&path)?;
    bytes[0] ^= 1;
    fs::write(path, bytes)?;
    assert!(java::ensure(&ctx, &c).await.is_err());
    for entry in ["jdk/../escaped.txt", "other/bin/extra.exe"] {
        let (_, c) = archive(&ctx, Some(entry))?;
        assert!(java::ensure(&ctx, &c).await.is_err());
        assert!(!installs.join("escaped.txt").exists());
    }
    let (_, mut c) = archive(&ctx, None)?;
    c.java["requiredFreeSpaceBytes"] = json!(2);
    assert!(java::ensure(&ctx, &c).await.is_err());
    assert_eq!(fs::read_dir(installs)?.count(), 0);
    Ok(())
}

#[test]
fn pack_logging_and_agent_order_at_entry_point() -> Result<()> {
    let (_root, req) = fixture()?;
    let ctx = context(&req)?;
    let c = components();
    let mut profile = Profile {
        id: "qa".into(),
        base: json!({"mainClass":"game.Main","assetIndex":{"id":"test"},
            "minecraftArguments":"--username ${auth_player_name} --assetsDir ${game_assets}"}),
        child: json!({}),
        classpath: vec!["game.jar".into()],
        natives: ctx.shared.join("natives"),
        virtual_assets: false,
        openal: None,
    };
    let hooks = Hooks {
        args: vec!["-javaagent:managed.jar".into()],
        notice_dir: None,
    };
    let build = |p: &Profile| -> Result<Vec<String>> {
        let (cmd, file) = arguments::command(&ctx, &c, p, &ctx.shared, &hooks)?;
        assert!(file.is_none());
        assert_eq!(cmd.get_current_dir(), Some(ctx.request.instance.as_path()));
        let env: BTreeMap<_, _> = cmd.get_envs().collect();
        let personal = req.minecraft.join("Personal");
        let temp = personal.join("Temp/Java").join(req.name()?);
        let home = personal.join("Home");
        for (key, path) in [
            ("TEMP", &temp),
            ("TMP", &temp),
            ("HOME", &home),
            ("USERPROFILE", &home),
            ("APPDATA", &home.join("AppData/Roaming")),
            ("LOCALAPPDATA", &home.join("AppData/Local")),
        ] {
            assert_eq!(
                env[std::ffi::OsStr::new(key)].map(std::path::Path::new),
                Some(path.as_path())
            );
            assert!(path.is_dir());
        }
        Ok(cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect())
    };
    let basic = build(&profile)?;
    assert!(
        !basic
            .iter()
            .any(|s| s.starts_with("-Dlog4j.") || s.contains("readTimeout"))
    );
    assert!(basic.windows(2).any(|x| x == ["--username", "Player"]));
    profile.base["logging"] = json!({"client":{"argument":"-Dlog4j.configurationFile=${path}","file":{"id":"native.xml"}}});
    assert!(
        build(&profile)?
            .iter()
            .any(|s| s.starts_with("-Dlog4j.configurationFile=") && s.ends_with("native.xml"))
    );
    let options = ctx.request.pack.join("launcher/jvm-args.txt");
    write_atomic(&options,b"\xef\xbb\xbf-Dauthor.choice=true\r\n-Dlog4j.configurationFile=config/log4j2.xml\n-javaagent:pack.jar\n-Dauthor.choice=false\n-Dfml.readTimeout=600\n")?;
    let args = build(&profile)?;
    let main = args.iter().position(|a| a == "game.Main").unwrap();
    assert_eq!(
        &args[main - 4..main],
        [
            "-Dlog4j.configurationFile=config/log4j2.xml",
            "-javaagent:pack.jar",
            "-Dauthor.choice=false",
            "-Dfml.readTimeout=600"
        ]
    );
    assert!(
        args[..main - 4]
            .iter()
            .any(|s| s == "-javaagent:managed.jar")
    );
    assert!(
        !args
            .iter()
            .any(|s| s.ends_with("native.xml") || s == "-Dauthor.choice=true")
    );
    profile.child = json!({"minecraftArguments":"--loader explicit"});
    let explicit = build(&profile)?;
    assert!(explicit.ends_with(&["--loader".into(), "explicit".into()]));
    assert!(!explicit.iter().any(|s| s == "--username"));
    profile.base["assetIndex"] = Value::Null;
    assert!(build(&profile).is_err());
    Ok(())
}
