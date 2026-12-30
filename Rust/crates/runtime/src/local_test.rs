//! Explicit local QA. The source tree is read-only. No Steam mod or real account enters this JVM.
use super::*;
use crate::{LaunchRequest, prepare};
use serde_json::Value;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};
#[path = "qa_agent.rs"]
mod qa_agent;
#[path = "qa_exit.rs"]
mod qa_exit;
#[path = "qa_matrix.rs"]
mod qa_matrix;
#[path = "qa_modpack.rs"]
mod qa_modpack;
#[path = "qa_world.rs"]
mod qa_world;

fn clean_fml() -> bool {
    std::env::var("LM_RUNTIME_INSTALL_FML").as_deref() == Ok("1")
}

fn historic_forge(mode: &str) -> Option<(&'static str, &'static str, u32)> {
    match mode {
        "forge12" => Some(("1.12.2", "14.23.5.2859", 8)),
        "forge16" => Some(("1.16.5", "36.2.34", 8)),
        "forge18" => Some(("1.18.2", "40.2.34", 17)),
        "forge19" => Some(("1.19.2", "43.2.10", 17)),
        _ => None,
    }
}

fn seed(source: &Path, root: &Path, mode: &str) -> Result<()> {
    let launcher = root.join("Launcher");
    let pack = root.join(format!("Packs/Проверка {mode}"));
    let mode = if mode == "hide" { "fabric" } else { mode };
    if let Some((game, loader, major)) = historic_forge(mode) {
        return write_json(
            &pack.join("portable-pack.json"),
            &serde_json::json!({
                "schemaVersion":1,"minecraftVersion":game,"loader":{"type":"forge","version":loader},
                "javaMajorVersion":major,"preserveWorldSettingsOnShare":true
            }),
        );
    }
    let index = match mode {
        "legacyfabric" => 0,
        "forge" => 1,
        "fabric" | "vanilla" | "quilt" => 2,
        "neoforge" => 3,
        "fabric21" => 4,
        _ => bail!("Unknown test"),
    };
    let fixture = crate::reference();
    let extra = serde_json::json!({"descriptor":{"schemaVersion":1,"minecraftVersion":"1.21.1","loader":{"type":"fabric","version":"0.19.5"}},
        "descriptorHash":"ba809b3b17b68de6164d9be7b93596c11502b53cf3a833a2dd82e36282a54cc3"});
    let descriptor = if index == 4 {
        &extra
    } else {
        &fixture["receipts"][index]
    };
    let major = match index {
        0 | 1 => 17,
        4 => 21,
        _ => 25,
    };
    let mut size = 0u64;
    let mut copy = |rel: &str, target: &Path, hash: &str| -> Result<()> {
        safe_join(root, target.strip_prefix(root)?)?;
        if matches(target, None, Some(hash)) {
            return Ok(());
        }
        let src = safe_join(source, Path::new(rel))?;
        ensure!(
            hash_file(&src, false)? == hash,
            "Исходный файл не прошёл проверку {rel}"
        );
        size += src.metadata()?.len();
        ensure!(size < 2 << 30, "Превышен размер исходных данных");
        fs::create_dir_all(target.parent().unwrap())?;
        fs::copy(src, target)?;
        Ok(())
    };
    let catalog = "Components/catalog.json";
    let value = json_file(&safe_join(source, Path::new(catalog))?, 16 << 20)?;
    let raw = value["catalogJson"].as_str().context("Missing catalog")?;
    ensure!(value["catalogSha256"] == sha256(raw.as_bytes()));
    write_json(&launcher.join(catalog), &value)?;
    let doc: Value = serde_json::from_str(raw)?;
    for a in doc["artifacts"].as_array().unwrap().iter().filter(|a| {
        matches!(
            a["id"].as_str(),
            Some("native-interop" | "notice-overlay" | "identity-adapter")
        )
    }) {
        let rel = format!(
            "Components/objects/{}/{}",
            text(a, "sha256")?,
            text(a, "fileName")?
        );
        copy(&rel, &launcher.join(&rel), text(a, "sha256")?)?;
    }
    if let Some(transport) = crate::catalog::transport(
        &doc["steamCatalog"],
        text(&descriptor["descriptor"], "minecraftVersion")?,
        if mode == "fabric21" { "fabric" } else { mode },
        false,
    ) {
        let hash = text(transport, "sha256")?;
        let id = transport["cacheFileId"]
            .as_u64()
            .unwrap_or(u64::from_str_radix(&hash[..15], 16)? + 1);
        let rel = format!(
            "ManagedComponents/e4steam/{id}/{}",
            text(transport, "fileName")?
        );
        copy(&rel, &launcher.join(&rel), hash)?;
    }
    let pin = doc["javaCatalog"]["releases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["majorVersion"] == major)
        .context("Нет Java 17")?;
    let rel = format!(
        "ManagedComponents/java-runtime/{}/{}",
        text(pin, "runtimeId")?.replace('+', "_"),
        text(pin, "archiveFileName")?
    );
    copy(&rel, &launcher.join(&rel), text(pin, "archiveSha256")?)?;

    let receipts = safe_join(source, Path::new("PackRuntimes"))?;
    for item in fs::read_dir(&receipts)? {
        let rel = Path::new(&item?.file_name()).join(".portable-runtime.json");
        let Ok(receipt) = json_file(&safe_join(&receipts, &rel)?, 32 << 20) else {
            continue;
        };
        if receipt["descriptorHash"] != descriptor["descriptorHash"] {
            continue;
        }
        for (name, row) in receipt["files"].as_object().unwrap() {
            // This global manifest is refreshed by unrelated packs and is irrelevant offline.
            if !name.starts_with("Shared/") || name == "Shared/versions/version_manifest_v2.json" {
                continue;
            }
            if (mode == "fabric21" || clean_fml()) && !name.starts_with("Shared/assets/objects/") {
                continue;
            }
            copy(name, &launcher.join(name), text(row, "sha256")?)?;
        }
        if mode == "legacyfabric" {
            let jar = "Shared/versions/1.6.4/1.6.4.jar";
            copy(
                jar,
                &pack.join(text(&descriptor["descriptor"], "clientJar")?),
                text(&receipt["files"][jar], "sha256")?,
            )?;
        }
        if !clean_fml() && matches!(mode, "legacyfabric" | "forge" | "fabric" | "neoforge") {
            let id = text(descriptor, "profileId")?;
            let dir = format!("Shared/versions/{id}");
            let sidecar = format!("{dir}/.portable-loader.json");
            if !launcher.join(&sidecar).exists() {
                let owner = json_file(
                    &safe_join(
                        source,
                        Path::new(&format!("{dir}/.portable-profile-owner.json")),
                    )?,
                    128 << 10,
                )?;
                copy(
                    &sidecar,
                    &launcher.join(&sidecar),
                    text(&owner["files"], ".portable-loader.json")?,
                )?;
            }
        }
        if mode == "forge" && !clean_fml() {
            for (rel, hash) in [
                (
                    "Shared/libraries/net/minecraft/client/1.20.1-20230612.114412/client-1.20.1-20230612.114412-srg.jar",
                    "e2e940fe7ca0a9fba5a5c11ad2cf3e2f7df91bbf51d12af22cdde7af18adc344",
                ),
                (
                    "Shared/libraries/net/minecraft/client/1.20.1-20230612.114412/client-1.20.1-20230612.114412-mappings.txt",
                    "67bfc33ef0c7103f002d6ac134f8eddd3d67e2ce45d266e83816d1a2e2c9b01d",
                ),
                (
                    "Shared/libraries/de/oceanlabs/mcp/mcp_config/1.20.1-20230612.114412/mcp_config-1.20.1-20230612.114412-mappings-merged.txt",
                    "43660881d0a5fff41cbde7a818726a8c950c39b1380b65cbc3b2d3290963bff1",
                ),
            ] {
                copy(rel, &launcher.join(rel), hash)?;
            }
            let version = "1.20.1-47.4.29";
            let rel = format!("Shared/installers/forge/{version}/forge-{version}-installer.jar");
            let sidecar = format!("{rel}.verified-sha1");
            let expected =
                String::from_utf8(read(&safe_join(source, Path::new(&sidecar))?, 1024)?)?;
            let expected = expected.trim();
            verify_hex(expected, 40)?;
            let original = safe_join(source, Path::new(&rel))?;
            ensure!(matches(&original, None, Some(expected)));
            let dest = launcher.join(&rel);
            copy(&rel, &dest, &hash_file(&original, false)?)?;
            fs::write(launcher.join(sidecar), expected)?;
            let (info, _) = crate::loaders::installer_info(&dest)?;
            for lib in crate::loaders::companions(&source.join("Shared"), &info, version)? {
                ensure!(lib.valid(), "Missing FML module");
                let rel = lib.dest.strip_prefix(source)?;
                copy(
                    &rel.to_string_lossy(),
                    &launcher.join(rel),
                    &hash_file(&lib.dest, false)?,
                )?;
            }
        }
        let mut manifest = descriptor["descriptor"].clone();
        if mode == "vanilla" {
            manifest["loader"] = serde_json::json!({"type":"vanilla"});
        }
        if mode == "quilt" {
            manifest["loader"] =
                serde_json::json!({"type":"quilt","version":std::env::var("LM_RUNTIME_QUILT")?});
        }
        write_json(&pack.join("portable-pack.json"), &manifest)?;
        eprintln!("Copied and verified {size} bytes. No mutable player files.");
        return Ok(());
    }
    bail!("Нет исходной квитанции")
}

async fn close_game(game: &mut RunningGame, mc: &Path) -> Result<()> {
    let started = Instant::now();
    let mut appeared = None;
    let profile = std::env::var("LM_RUNTIME_PROFILE").unwrap_or_default();
    let entry_timeout = if qa_matrix::enabled()
        && (std::env::var("LM_RUNTIME_ATM9").as_deref() == Ok("1")
            || matches!(
                std::env::var("LM_RUNTIME_MATRIX_HEAP").as_deref(),
                Ok("6" | "8")
            )) {
        600
    } else if qa_modpack::enabled() {
        300
    } else {
        180
    };
    // Historical Forge brings up the GLFW window early, while worker threads
    // still modify the resources. Avoid requesting shutdown during bootstrap.
    let visible_for = if profile == "forge19" {
        55
    } else if historic_forge(&profile).is_some() {
        35
    } else {
        10
    };
    // On a first NeoForge launch the SDL splash is a different window.
    // Wait until this specific QA client has completed resource loading.
    let mut ready =
        !(qa_modpack::enabled() || qa_world::enabled() || clean_fml() && profile == "neoforge");
    game.mark_playtime_ready("local-runtime-test")?;
    ensure!(live_sessions(mc)?.iter().any(|s| s.process_id == game.id()
        && s.playtime_repository.as_deref() == Some("local-runtime-test")));
    if qa_agent::enabled() {
        // The isolated fixture exits the JVM itself after returning to the title.
        let status = tokio::time::timeout(Duration::from_secs(720), game.child.wait()).await??;
        ensure!(status.success(), "Exit {status}");
        eprintln!("Agent client exited normally after {:?}", started.elapsed());
        return Ok(());
    }
    loop {
        if let Some(exit) = game.child.try_wait()? {
            bail!("Early JVM exit {exit}")
        }
        let pid = game.id();
        let visible = if std::env::var_os("LM_RUNTIME_EXIT_DIAGNOSTIC").is_some() {
            // A GUI call may wait for the JVM. Keep the debug event thread pumping.
            let root = mc.to_owned();
            tokio::task::spawn_blocking(move || crate::placement::Tracker::new(&root).tick(pid))
                .await?
        } else {
            game.tracker.tick(pid)
        };
        if !ready
            && visible
            && game.tail().is_ok_and(|log| {
                log.lines().any(|line| {
                    if qa_world::enabled() {
                        return line.contains("ExamplePlayer joined the game")
                            || (line.contains("ExamplePlayer")
                                && line.contains("logged in with entity id"));
                    }
                    if profile == "forge19" {
                        return line.contains("Render thread")
                            && (line.contains("Sound engine started")
                                || line.contains("minecraft:textures/atlas/paintings.png"));
                    }
                    line.contains("[Render thread/INFO]")
                        && if qa_modpack::enabled() {
                            // Pinned pack's log4j layout appends formatting markers.
                            line.contains("Transitioning to TitleScreen")
                                || line.contains(
                                    "[Iris]: Creating pipeline for dimension minecraft:overworld",
                                )
                        } else {
                            line.contains("Loaded ") && line.ends_with(" entity animations")
                        }
                })
            })
        {
            ready = true;
            eprintln!("Client resources ready after {:?}", started.elapsed());
        }
        if visible
            && ready
            && appeared
                .get_or_insert_with(|| {
                    eprintln!("Window after {:?}", started.elapsed());
                    Instant::now()
                })
                .elapsed()
                > Duration::from_secs(visible_for)
        {
            use windows_sys::Win32::Foundation::HWND;
            unsafe extern "system" fn close(hwnd: HWND, expected: isize) -> i32 {
                // SAFETY: the Child is still owned and not exited. Ignore all unrelated windows.
                unsafe {
                    let mut actual = 0;
                    if GetWindowThreadProcessId(hwnd, &mut actual) != 0
                        && actual == expected as u32
                        && IsWindowVisible(hwnd) != 0
                    {
                        let mut buf = [0; 128];
                        let n = GetClassNameW(hwnd, buf.as_mut_ptr(), 128).clamp(0, 128) as usize;
                        let name = String::from_utf16_lossy(&buf[..n]);
                        if name.starts_with("LWJGL")
                            || name.starts_with("GLFW")
                            || name.starts_with("SDL")
                        {
                            eprintln!("Renderer class {name}");
                            if name == "LWJGL"
                                && std::env::var("LM_RUNTIME_MENU_EXIT").as_deref() == Ok("1")
                            {
                                use windows_sys::Win32::UI::WindowsAndMessaging::*;
                                let mut rc = windows_sys::Win32::Foundation::RECT::default();
                                if GetClientRect(hwnd, &mut rc) != 0 {
                                    let (x, y) =
                                        (rc.right / 2 + 51, rc.bottom / 4 + 48 + 72 + 12 + 10);
                                    eprintln!(
                                        "Client {}x{} menu Quit {x} {y}",
                                        rc.right, rc.bottom
                                    );
                                    let pos = (x + (y << 16)) as isize;
                                    PostMessageW(hwnd, WM_MOUSEMOVE, 0, pos);
                                    std::thread::sleep(Duration::from_millis(400));
                                    PostMessageW(hwnd, WM_LBUTTONDOWN, 1, pos);
                                    std::thread::sleep(Duration::from_millis(100));
                                    PostMessageW(hwnd, WM_LBUTTONUP, 0, pos);
                                }
                            } else {
                                PostMessageW(hwnd, WM_CLOSE, 0, 0);
                                // The pinned UniversIO distribution asks for confirmation
                                // via QuitConfirmScreen. Direct messages go only to the
                                // already-owned synthetic client, never the foreground app.
                                if name == "GLFW30"
                                    && std::env::var("LM_RUNTIME_PACK").as_deref()
                                        == Ok("universio")
                                {
                                    use windows_sys::Win32::UI::WindowsAndMessaging::{
                                        GetWindowTextW, WM_KEYDOWN, WM_KEYUP,
                                    };
                                    std::thread::sleep(Duration::from_secs(2));
                                    for (key, scan) in [(9, 15), (13, 28)] {
                                        // Tab, Enter
                                        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), 128)
                                            .clamp(0, 128)
                                            as usize;
                                        if String::from_utf16_lossy(&buf[..n]) != "Проверка forge19"
                                            || GetWindowThreadProcessId(hwnd, &mut actual) == 0
                                            || actual != expected as u32
                                        {
                                            break;
                                        }
                                        let flags = 1 + (scan << 16);
                                        PostMessageW(hwnd, WM_KEYDOWN, key, flags);
                                        PostMessageW(hwnd, WM_KEYUP, key, flags | 0xc000_0000);
                                        std::thread::sleep(Duration::from_millis(350));
                                    }
                                }
                            }
                        }
                    }
                }
                1
            }
            // SAFETY: enumeration is synchronous and the callback takes a numeric PID.
            eprintln!("Requesting game exit after {:?}", started.elapsed());
            tokio::task::spawn_blocking(move || unsafe {
                use windows_sys::Win32::UI::HiDpi::*;
                let previous =
                    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                EnumWindows(Some(close), pid as isize);
                if !previous.is_null() {
                    SetThreadDpiAwarenessContext(previous);
                }
            })
            .await?;
            let deadline = if qa_modpack::enabled() {
                120
            } else if qa_world::enabled() {
                60
            } else {
                20
            };
            let status =
                tokio::time::timeout(Duration::from_secs(deadline), game.child.wait()).await??;
            ensure!(status.success(), "Exit {status}");
            eprintln!("Game window visible for {visible_for} seconds. Normal exit {status}.");
            return Ok(());
        }
        ensure!(
            started.elapsed() < Duration::from_secs(entry_timeout),
            "No visible game window"
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

/// Compare LWJGL 2's native OpenAL loader with two spellings of the same
/// verified DLL directory. No game, Steam or audio playback is involved.
fn probe_openal(prepared: &PreparedGame) -> Result<()> {
    ensure!(prepared.java_major == 8);
    let instance = &prepared.request.instance;
    let dir = OwnedPath::directory(instance, "audio-probe")?;
    let home = dir.0.join("Home");
    let temp = dir.0.join("Temp");
    let command = |name: &str| -> Result<std::process::Command> {
        let java = safe_join(prepared.javaw.parent().unwrap(), Path::new(name))?;
        let mut cmd = std::process::Command::new(java);
        crate::java::configure(&mut cmd, &temp, &home)?;
        cmd.current_dir(instance);
        Ok(cmd)
    };
    let libs = prepared.request.minecraft.join("Launcher/Shared/libraries");
    let jar = safe_join(
        &libs,
        Path::new("org/lwjgl/lwjgl/lwjgl/2.9.4-nightly-20150209/lwjgl-2.9.4-nightly-20150209.jar"),
    )?;
    let file = dir.0.join("AudioProbe.java");
    fs::write(
        &file,
        r#"public class AudioProbe {
        public static void main(String[] args) throws Exception {
            org.lwjgl.openal.AL.create();
            if (!org.lwjgl.openal.AL.isCreated()) throw new IllegalStateException();
            org.lwjgl.openal.AL.destroy();
        }
    }"#,
    )?;
    let compile = command("javac.exe")?
        .arg(format!("-J-Duser.home={}", home.display()))
        .arg(format!("-J-Djava.io.tmpdir={}", temp.display()))
        .args(["-J-XX:-UsePerfData", "-proc:none", "-cp"])
        .arg(&jar)
        .arg(&file)
        .output()?;
    ensure!(
        compile.status.success(),
        "{}",
        String::from_utf8_lossy(&compile.stderr)
    );
    let natives = safe_join(
        &prepared.request.minecraft,
        Path::new("Launcher/Shared/versions/1.12.2-forge-14.23.5.2859/natives"),
    )?;
    let actual: Vec<_> = prepared
        .command
        .get_args()
        .filter_map(|arg| arg.to_str()?.strip_prefix("-Djava.library.path="))
        .collect();
    ensure!(actual.len() == 1 && actual[0].is_ascii());
    let aliases: Vec<_> = std::env::split_paths(actual[0]).collect();
    ensure!(aliases.len() == 1 && aliases[0].is_relative());
    ensure!(fs::canonicalize(&natives)? == fs::canonicalize(instance.join(&aliases[0]))?);
    for (label, path) in [
        ("default", natives.display().to_string()),
        ("absolute", natives.display().to_string()),
        ("relative", actual[0].to_owned()),
    ] {
        let mut java = command("java.exe")?;
        if label != "default" {
            java.arg("-Dfile.encoding=UTF-8");
        }
        let outcome = java
            .arg("-XX:-UsePerfData")
            .arg(format!("-Duser.home={}", home.display()))
            .arg(format!("-Djava.io.tmpdir={}", temp.display()))
            .arg(format!("-Djava.library.path={path}"))
            .arg("-cp")
            .arg(std::env::join_paths([&jar, &dir.0])?)
            .arg("AudioProbe")
            .output()?;
        eprintln!(
            "OpenAL {label} {} {}",
            outcome.status,
            String::from_utf8_lossy(&outcome.stderr)
        );
        ensure!(label != "relative" || outcome.status.success());
    }
    Ok(())
}

/// Exercise the real JVM and our child handle without starting Minecraft or
/// touching a world. The marker and low heap are specific to this fixture.
async fn probe_child(mut prepared: PreparedGame, kind: &str) -> Result<()> {
    ensure!(prepared.java_major == 17 && matches!(kind, "oom" | "fml"));
    let dir = OwnedPath::directory(&prepared.request.instance, "child-probe")?;
    let java = safe_join(prepared.javaw.parent().unwrap(), Path::new("java.exe"))?;
    let mut command = std::process::Command::new(java);
    let tmp = dir.0.join("Temp");
    let home = dir.0.join("Home");
    crate::java::configure(&mut command, &tmp, &home)?;
    let code = r#"import java.nio.file.*;
class Probe {
    public static void main(String[] args) throws Exception {
        Thread.sleep(2500);
        if (args[0].equals("oom")) {
            System.out.println(new byte[128 * 1024 * 1024].length);
        } else {
            Files.writeString(Path.of("logs/latest.log"), "[20:35:24] [Render thread/INFO]: Closing FML Loader 4d770bcd\n[20:35:24] [Render thread/INFO]: Clearing ModLoader\n");
            Thread.sleep(45000);
        }
    }
}"#;
    fs::write(dir.0.join("Probe.java"), code)?;
    command
        .current_dir(&dir.0)
        .arg(format!("-Duser.home={}", home.display()))
        .arg(format!("-Djava.io.tmpdir={}", tmp.display()))
        .args([
            "-Xms16m",
            "-Xmx64m",
            "-XX:+ExitOnOutOfMemoryError",
            "-XX:-HeapDumpOnOutOfMemoryError",
            "--source",
            "17",
            "Probe.java",
            kind,
        ]);
    prepared.command = command;
    prepared.request.instance = dir.0.clone();
    let start = Instant::now();
    let game = prepared.start().await?;
    let result = game.wait_report().await;
    if kind == "oom" {
        let error = result.err().context("Expected OOM")?;
        ensure!(error.downcast_ref::<MemoryIssue>() == Some(&MemoryIssue::Heap(2)));
        ensure!(
            fs::read_to_string(dir.0.join("logs/launcher-console.log"))?
                .contains("OutOfMemoryError: Java heap space")
        );
    } else {
        let exit = result?;
        ensure!(exit.ended_after_shutdown && start.elapsed() >= Duration::from_secs(20));
    }
    eprintln!(
        "Synthetic {kind} on Temurin 17 verified after {:?}",
        start.elapsed()
    );
    Ok(())
}

async fn check(source: &Path, mc: &Path, mode: &str) -> Result<()> {
    if matches!(mode, "verify" | "verify-26" | "repair-vanilla") {
        ensure!(std::env::var("LM_RUNTIME_REUSE").as_deref() == Ok("1"));
        return verify_installed(mc, mode).await;
    }
    let name = if qa_matrix::enabled() {
        ensure!(mode == "matrix" && qa_world::enabled());
        qa_matrix::name()?
    } else {
        seed(source, mc, mode)?;
        format!("Проверка {mode}")
    };
    let _saves = if qa_modpack::enabled() {
        Some(qa_modpack::SavesLink::new(mc, &name)?)
    } else {
        None
    };
    let pack = if qa_modpack::enabled() {
        Some(qa_modpack::stage(source, mc, &name).await?)
    } else {
        None
    };
    let instance = mc.join("Personal/Instances").join(&name);
    ensure!(pack.as_ref().is_none_or(|p| p.instance_dir == instance));
    fs::create_dir_all(&instance)?;
    let options = safe_join(&instance, Path::new("options.txt"))?;
    let mut text = String::new();
    if options.exists() {
        for line in fs::read_to_string(&options)?.lines() {
            if !matches!(
                line.split(':').next(),
                Some("guiScale" | "music" | "sound" | "soundCategory_master")
            ) {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    text.push_str("guiScale:1\nmusic:0.0\nsound:0.0\nsoundCategory_master:0.0\n");
    fs::write(options, text)?;
    let heap = if qa_matrix::enabled() {
        let gb = std::env::var("LM_RUNTIME_MATRIX_HEAP").map_or(Ok(4), |s| s.parse::<u32>())?;
        ensure!(matches!(gb, 4 | 6 | 8), "Unexpected QA heap size");
        gb
    } else if pack.is_some() {
        4
    } else {
        2
    };
    let request = || {
        let mut r = LaunchRequest::new(
            mc,
            mc.join("Packs").join(&name),
            &instance,
            "ExamplePlayer",
            "12345678-1234-4234-8234-123456789012",
            0,
            heap,
        );
        r.offline = historic_forge(mode).is_none()
            && !clean_fml()
            && !qa_world::enabled()
            && (!matches!(mode, "vanilla" | "quilt" | "fabric21")
                || std::env::var("LM_RUNTIME_INSTALL_LOADER").as_deref() != Ok("0.30.2"));
        r.window_size = Some((854, 480));
        r.extra_jvm.push(format!(
            "-XX:ErrorFile={}",
            mc.join("java-error.log").display()
        ));
        r
    };
    let before = Instant::now();
    let prepared = prepare(request(), |p| {
        if p.label == "Проверка адаптера"
            || (clean_fml() || qa_matrix::enabled() || historic_forge(mode).is_some())
                && p.done == 0
        {
            eprintln!("{} {}/{}", p.label, p.done, p.total);
        }
    })
    .await?;
    eprintln!("Java {} {}", prepared.java_major, prepared.profile_id);
    eprintln!("Initial prepare {:?}", before.elapsed());
    if clean_fml()
        || historic_forge(mode).is_some()
        || qa_matrix::enabled()
            && pack
                .as_ref()
                .is_some_and(|p| matches!(p.descriptor.loader.kind.as_str(), "neoforge" | "forge"))
    {
        let shared = mc.join("Launcher/Shared");
        ensure!(!shared.join("launcher_profiles.json").exists());
        let dir = shared.join("versions").join(&prepared.profile_id);
        let receipt = json_file(&dir.join(".portable-loader.json"), 16 << 20)?;
        let outputs = receipt["loaderFiles"]
            .as_array()
            .context("Missing loader outputs")?;
        ensure!(!outputs.is_empty());
        eprintln!(
            "Verified {} loader outputs, profile {}",
            outputs.len(),
            hash_file(&dir.join(format!("{}.json", prepared.profile_id)), false)?
        );
    }
    drop(prepared);
    if qa_agent::enabled() {
        return qa_agent::play(mc, &instance, request).await;
    }
    let game_request = || -> Result<LaunchRequest> {
        let mut req = request();
        if let Some(pack) = &pack
            && pack.reserve_memory_mb() != 0
        {
            qa_matrix::configure_ai(&mut req, pack)?;
        }
        Ok(req)
    };
    let before = Instant::now();
    let mut next = game_request()?;
    next.offline = true;
    let mut prepared = prepare(next, |_| {}).await?;
    eprintln!("Repeat prepare {:?}", before.elapsed());
    if let Ok(kind) = std::env::var("LM_RUNTIME_CHILD_PROBE") {
        if kind == "openal" {
            ensure!(mode == "forge12");
            return probe_openal(&prepared);
        }
        ensure!(mode == "legacyfabric");
        probe_child(prepared, &kind).await?;
        ensure!(live_sessions(mc)?.is_empty());
        return Ok(());
    }
    if mode == "legacyfabric" && std::env::var("LM_RUNTIME_SKIP_OVERLAY").as_deref() == Ok("1") {
        use std::os::windows::process::CommandExt;
        let original = &prepared.command;
        let mut control = std::process::Command::new(original.get_program());
        control.args(
            original
                .get_args()
                .filter(|s| !s.to_string_lossy().ends_with("launcher-notice-agent.jar")),
        );
        for (name, value) in original.get_envs() {
            if let Some(v) = value {
                control.env(name, v);
            } else {
                control.env_remove(name);
            }
        }
        control.current_dir(&instance).creation_flags(0x08000000);
        prepared.command = control;
        eprintln!("Differential control without the overlay agent");
    }
    if qa_world::enabled() {
        return qa_world::play(mc, &instance, prepared, game_request).await;
    }
    launch(prepared, mc, None).await
}

/// Recheck staged profiles only. The repair case targets the synthetic
/// Vanilla fixture after reseeding a different profile from a 558 receipt.
async fn verify_installed(mc: &Path, mode: &str) -> Result<()> {
    use crate::receipts::base_checks;
    let repair_vanilla = mode == "repair-vanilla";
    if mode == "verify-26" {
        base_checks::staged(mc, false)?;
    }
    let mut checked = 0;
    let mut errors = Vec::new();
    for entry in fs::read_dir(safe_join(mc, Path::new("Packs"))?)? {
        let name = entry?.file_name();
        let label = name.to_str().context("Unknown pack path")?;
        if mode == "verify-26" && !base_checks::INSTANCES.contains(&label) {
            continue;
        }
        let pack = safe_join(mc, &Path::new("Packs").join(&name))?;
        let instance = safe_join(mc, &Path::new("Personal/Instances").join(&name))?;
        if !pack.is_dir() || !instance.is_dir() || repair_vanilla && label != "Проверка vanilla"
        {
            continue;
        }
        let desc = crate::Descriptor::read(&pack)?;
        let request = || {
            LaunchRequest::new(
                mc,
                &pack,
                &instance,
                "ExamplePlayer",
                "12345678-1234-4234-8234-123456789012",
                0,
                4,
            )
        };
        if repair_vanilla {
            ensure!(desc.loader == "vanilla" && desc.game == "26.3");
            let profile = mc.join("Launcher/Shared/versions/26.3/26.3.json");
            eprintln!("Vanilla before {}", hash_file(&profile, false)?);
            drop(prepare(request(), |_| {}).await?);
            eprintln!("Vanilla after {}", hash_file(&profile, false)?);
        }
        let mut req = request();
        req.offline = true;
        let release = req.release;
        let prepared = match prepare(req, |_| {}).await {
            Ok(p) => p,
            Err(e) => {
                errors.push(format!("{label}: {e:#}"));
                continue;
            }
        };
        let steam = crate::cached_steam_catalog(mc, release).context("Missing Steam catalogue")?;
        let transport = crate::catalog::transport(
            &steam,
            &desc.game,
            &desc.loader,
            desc.sharing && prepared.java_major == 8,
        );
        if let Some(pin) = transport {
            let file = text(pin, "fileName")?;
            let path = safe_join(&instance, &Path::new("mods").join(file))?;
            ensure!(matches(
                &path,
                pin["sizeBytes"].as_u64(),
                Some(text(pin, "sha256")?)
            ));
            eprintln!("Verified {label} {} {file}", prepared.profile_id);
        } else {
            eprintln!("Verified {label} {} without Steam mod", prepared.profile_id);
        }
        checked += 1;
    }
    ensure!(errors.is_empty(), "{}", errors.join("\n"));
    if mode == "verify-26" {
        ensure!(checked == base_checks::INSTANCES.len());
        base_checks::staged(mc, true)?;
    }
    ensure!(checked > 0);
    eprintln!("Offline profiles checked: {checked}");
    Ok(())
}

async fn launch(
    mut prepared: PreparedGame,
    mc: &Path,
    generated: Option<&qa_modpack::ConnectorCache>,
) -> Result<()> {
    // Repeat before every JVM start, including when reopening a test world.
    if qa_modpack::enabled() {
        qa_modpack::disable_voice(&prepared.request.instance)?;
    }
    let mods = safe_join(&prepared.request.instance, Path::new("mods"))?;
    if mods.exists() {
        for entry in fs::read_dir(&mods)? {
            let name = entry?.file_name();
            let path = safe_join(&mods, Path::new(&name))?;
            if qa_modpack::enabled() && path.is_dir() {
                if name == ".connector" {
                    let first = generated.context("Unexpected cache before the first session")?;
                    ensure!(
                        first
                            == &qa_modpack::connector_cache(
                                &prepared.request.instance,
                                &prepared.request.pack
                            )?
                    );
                    continue;
                }
                qa_modpack::verify_version_mods(&path, &prepared.request.pack)?;
                continue;
            }
            let file = name.to_string_lossy().to_ascii_lowercase();
            if qa_modpack::enabled() && (name == ".gitkeep" || file.ends_with(".txt")) {
                qa_modpack::verify_pack_note(&path, &prepared.request.pack)?;
                continue;
            }
            ensure!(
                path.is_file() && file.ends_with(".jar"),
                "Unexpected mods entry {file}"
            );
            if qa_modpack::enabled() && !file.starts_with("e4steam-") {
                continue;
            }
            ensure!(file.starts_with("e4steam-"));
            fs::remove_file(path)?;
        }
    }
    let _trace = qa_exit::trace(&mut prepared.command);
    let endpoint = qa_matrix::check_ai(&prepared)?;
    let mut game = prepared.start().await?;
    let outcome = close_game(&mut game, mc).await;
    if outcome.is_err() {
        let _ = game.child.kill().await;
    }
    game.forget();
    outcome?;
    if let Some(addr) = endpoint {
        qa_matrix::released(addr).await?;
    }
    ensure!(live_sessions(mc)?.is_empty());
    Ok(())
}

#[test]
#[ignore = "Explicit scratch only. Starts the specified local client without transport or account"]
fn offline_game_window() -> Result<()> {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .to_path_buf();
    let parent = safe_join(
        &root,
        Path::new(if clean_fml() {
            "artifacts/agent-runs/rust-migration/runtime-installers"
        } else {
            "artifacts/agent-runs/rust-migration/runtime"
        }),
    )?;
    ensure!(parent.parent().unwrap().join("RUN.json").is_file());
    ensure!(std::env::var("LM_RUNTIME_RUN_GAME").as_deref() == Ok("1"));
    let source = PathBuf::from(
        std::env::var_os("LM_RUNTIME_REFERENCE_SHARED").context("Missing reference path")?,
    );
    let mode = if qa_matrix::enabled() {
        "matrix".to_owned()
    } else {
        std::env::var("LM_RUNTIME_PROFILE")?
    };
    segment(&mode)?;
    ensure!(!qa_agent::enabled() || qa_matrix::enabled() && qa_world::enabled());
    ensure!(
        !qa_world::enabled()
            || mode == "vanilla"
            || qa_modpack::enabled()
                && matches!(
                    mode.as_str(),
                    "hide" | "neoforge" | "forge" | "fabric" | "matrix"
                )
    );
    ensure!(!clean_fml() || matches!(mode.as_str(), "forge" | "neoforge"));
    if mode == "verify-base" {
        let path = safe_join(&parent, Path::new("Игра QA"))?;
        ensure!(fs::read(path.join(".runtime-qa"))? == b"lm-runtime-qa");
        return crate::receipts::base_checks::staged(
            &safe_join(&path, Path::new("Minecraft"))?,
            false,
        );
    }
    fs::create_dir_all(&parent)?;
    let scratch = if std::env::var("LM_RUNTIME_REUSE").as_deref() == Ok("1") {
        let path = safe_join(&parent, Path::new("Игра QA"))?;
        let owner = path.join(".runtime-qa");
        if !path.exists() {
            fs::create_dir(&path)?;
            fs::write(&owner, b"lm-runtime-qa")?;
        }
        ensure!(fs::read(owner)? == b"lm-runtime-qa");
        path
    } else {
        OwnedPath::directory(&parent, "Игра QA")?.release()
    };
    let transient = (std::env::var("LM_RUNTIME_REUSE").as_deref() != Ok("1"))
        .then(|| OwnedPath(scratch.clone()));
    let mc = safe_join(&scratch, Path::new("Minecraft"))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let started = std::time::SystemTime::now();
    let result = runtime.block_on(check(
        source.parent().context("Missing Launcher")?,
        &mc,
        &mode,
    ));
    let log_name = if qa_matrix::enabled() {
        qa_matrix::name()?
    } else {
        format!("Проверка {mode}")
    };
    let log_path = mc
        .join("Personal/Instances")
        .join(log_name)
        .join("logs/launcher-console.log");
    if result.is_err()
        && let Ok(stamp) = log_path.metadata().and_then(|m| m.modified())
        && stamp >= started
        && let Ok(log) = fs::read_to_string(log_path)
    {
        for line in log
            .lines()
            .rev()
            .take(15)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
        {
            eprintln!("{line}");
        }
    }
    let error_path = mc.join("java-error.log");
    if let Ok(stamp) = error_path.metadata().and_then(|m| m.modified())
        && stamp >= started
        && let Ok(log) = read(&error_path, 4 << 20)
    {
        for line in String::from_utf8_lossy(&log).lines().take(14) {
            eprintln!("{line}");
        }
    }
    drop(transient);
    result
}
