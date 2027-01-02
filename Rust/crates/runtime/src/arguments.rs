use crate::{
    LaunchRequest, Preparation,
    catalog::Components,
    game::{Profile, allowed},
    identity::Hooks,
    java,
    store::*,
};
use anyhow::{Context, Result, bail, ensure};
use lm_io::{safe_join, write_atomic};
use lm_steam::SteamId;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Command,
};
use windows_sys::Win32::Globalization::{GetACP, WideCharToMultiByte};

fn heap_flags(gb: u32) -> Vec<String> {
    let small = gb <= 4;
    let floor = (100.0 / gb as f64).round().clamp(1., 20.) as u32;
    let ceiling = (200.0 / gb as f64).round().clamp(floor as f64, 40.) as u32;
    let mut args = vec![
        "-XX:+UseG1GC".into(),
        "-XX:+ParallelRefProcEnabled".into(),
        format!("-XX:MaxGCPauseMillis={}", if small { 150 } else { 50 }),
        "-XX:+UnlockExperimentalVMOptions".into(),
        format!("-XX:G1NewSizePercent={floor}"),
        format!("-XX:G1MaxNewSizePercent={ceiling}"),
        format!("-XX:G1HeapRegionSize={}M", if small { 8 } else { 32 }),
        format!("-XX:G1ReservePercent={}", if small { 20 } else { 15 }),
    ];
    if small {
        args.extend(
            [
                "-XX:InitiatingHeapOccupancyPercent=20",
                "-XX:+DisableExplicitGC",
            ]
            .map(str::to_owned),
        );
    } else {
        args.push("-XX:+ExplicitGCInvokesConcurrent".into());
    }
    args
}
fn xms(gb: u32) -> u32 {
    if gb <= 4 { 1024 } else { gb * 1024 }
}
fn paired(option: &str) -> bool {
    matches!(
        option,
        "-cp"
            | "-classpath"
            | "--class-path"
            | "-p"
            | "--module-path"
            | "--upgrade-module-path"
            | "--add-modules"
            | "--limit-modules"
            | "--add-reads"
            | "--add-exports"
            | "--add-opens"
            | "--patch-module"
    )
}
fn property(arg: &str) -> Option<&str> {
    arg.strip_prefix("-D")
        .map(|v| v.split('=').next().unwrap_or_default())
        .filter(|s| !s.is_empty())
}
fn managed_option(option: &str) -> bool {
    matches!(
        property(option),
        Some(
            "lanminecraft.route"
                | "lanminecraft.skin.export"
                | "lanminecraft.bind"
                | "lanminecraft.exe"
                | "lanminecraft.packHash"
                | "lanminecraft.allowSteam"
                | "lanminecraft.telemetry"
                | "lanminecraft.tickets"
                | "lanminecraft.notice.directory"
        )
    )
}
fn merge(base: Vec<String>, main: &str, extras: Vec<String>) -> Result<Vec<String>> {
    let mut positions = base.iter().enumerate().filter(|(_, v)| *v == main);
    let (mut boundary, _) = positions
        .next()
        .context("В команде нет точки входа Minecraft")?;
    ensure!(
        positions.next().is_none(),
        "Неоднозначная точка входа Minecraft"
    );
    if extras.is_empty() {
        return Ok(base);
    }
    if boundary > 0 && matches!(base[boundary - 1].as_str(), "-m" | "--module" | "-jar") {
        boundary -= 1;
    }
    let mut last = BTreeMap::new();
    let mut values = BTreeSet::new();
    let mut i = 0;
    while i < extras.len() {
        if paired(&extras[i]) {
            i += 1;
            ensure!(i < extras.len(), "У параметра JVM отсутствует значение");
            values.insert(i);
        } else if let Some(k) = property(&extras[i]) {
            last.insert(k, i);
        }
        i += 1;
    }
    let mut result = Vec::new();
    let mut i = 0;
    while i < boundary {
        if paired(&base[i]) {
            ensure!(i + 1 < boundary, "Пропущено значение парного ключа JVM");
            result.extend_from_slice(&base[i..i + 2]);
            i += 2;
        } else {
            if property(&base[i]).is_none_or(|k| !last.contains_key(k)) {
                result.push(base[i].clone());
            }
            i += 1;
        }
    }
    for (i, arg) in extras.iter().enumerate() {
        if values.contains(&i) || property(arg).is_none_or(|key| last.get(key) == Some(&i)) {
            result.push(arg.clone());
        }
    }
    result.extend(base.into_iter().skip(boundary));
    Ok(result)
}
fn expand(
    tokens: &Value,
    window: bool,
    subst: &impl Fn(&str) -> Result<String>,
) -> Result<Vec<String>> {
    let mut list = Vec::new();
    for item in tokens.as_array().into_iter().flatten() {
        if !allowed(item, window) {
            continue;
        }
        let value = if item.is_object() {
            &item["value"]
        } else {
            item
        };
        if let Some(s) = value.as_str() {
            list.push(subst(s)?);
        } else {
            for s in value.as_array().context("Неизвестный аргумент Minecraft")?
            {
                list.push(subst(s.as_str().context("Неверный параметр")?)?);
            }
        }
    }
    Ok(list)
}
fn native_agent_supported(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|s| s.eq_ignore_ascii_case("OpenAL-amd64.dll"))
}

/// LWJGL 2.9.4 with UTF-8 on Java 8 passes its absolute path through an ANSI
/// Windows API. Its OpenAL64.dll is not accepted by the older interop agent.
/// Use a single, equivalent ASCII spelling from the JVM working directory.
fn library_path(req: &LaunchRequest, profile: &Profile) -> Result<String> {
    let original = profile.natives.display().to_string();
    let Some((dll, hash)) = &profile.openal else {
        return Ok(original);
    };
    if original.is_ascii() || native_agent_supported(dll) {
        return Ok(original);
    }
    let root = &req.minecraft;
    let game = req.instance.strip_prefix(root)?;
    let natives = profile.natives.strip_prefix(root)?;
    let instance = safe_join(root, game)?;
    let dir = safe_join(root, natives)?;
    let mut relative = std::path::PathBuf::new();
    for _ in game.components() {
        relative.push("..");
    }
    relative.push(natives);
    let spelling = relative.display().to_string();
    if !spelling.is_ascii() || spelling.contains(';') {
        return Ok(original);
    }
    let name = Path::new("OpenAL64.dll");
    let file = safe_join(&dir, name)?;
    ensure!(
        dll.parent() == Some(dir.as_path())
            && dll
                .file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("OpenAL64.dll"))
            && std::fs::canonicalize(instance.join(relative))? == std::fs::canonicalize(&dir)?
            && matches(&file, None, Some(hash)),
        "Путь к проверенной библиотеке OpenAL изменился"
    );
    Ok(spelling)
}

fn compose(
    req: &LaunchRequest,
    shared: &Path,
    profile: &Profile,
    version_type: &str,
    extra: Vec<String>,
) -> Result<Vec<String>> {
    let base = &profile.base;
    let child = &profile.child;
    let main = profile.main()?;
    let cp = profile
        .classpath
        .iter()
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join(";");
    let asset_id = segment(text(&base["assetIndex"], "id")?)?;
    let assets = shared.join("assets");
    let virtual_assets = assets.join("virtual").join(asset_id);
    let (width, height) = req.window_size.unwrap_or_default();
    let window = width > 0 && height > 0;
    let legacy = profile.id.starts_with("legacyfabric-loader-") && base["id"] == "1.6.4";
    let account = SteamId::new(req.steam_id);
    let name = if legacy {
        account
            .map(lm_steam::legacy_name)
            .unwrap_or_else(|| req.nickname.clone())
    } else {
        req.nickname.clone()
    };
    let access = if req.access_token.is_empty() {
        account
            .map(|id| lm_steam::session_token(id, &req.nickname))
            .unwrap_or_else(|| "0".to_owned())
    } else {
        req.access_token.clone()
    };
    let replace = |s: &str| -> Result<String> {
        let mut out = String::new();
        let mut rest = s;
        while let Some((prefix, val)) = rest.split_once("\u{24}{") {
            let (key, tail) = val
                .split_once('}')
                .context("Незакрытая переменная запуска")?;
            out.push_str(prefix);
            match key {
                "auth_player_name" => out.push_str(&name),
                "auth_uuid" => out.push_str(&req.uuid),
                "auth_access_token" | "auth_session" => out.push_str(&access),
                "auth_xuid" | "xuid" => (),
                "user_type" => out.push_str("mojang"),
                "user_properties" | "profile_properties" => out.push_str("{}"),
                "clientid" | "client_id" => out.push_str("clientId"),
                "version_name" => out.push_str(&profile.id),
                "version_type" => out.push_str(version_type),
                "launcher_name" => out.push_str("LANMinecraft"),
                "launcher_version" => out.push('1'),
                "assets_index_name" => out.push_str(asset_id),
                "assets_root" => out.push_str(&assets.to_string_lossy()),
                "game_assets" => out.push_str(
                    &if profile.virtual_assets {
                        &virtual_assets
                    } else {
                        &assets
                    }
                    .to_string_lossy(),
                ),
                "game_directory" => out.push_str(&req.instance.to_string_lossy()),
                "natives_directory" => out.push_str(&profile.natives.to_string_lossy()),
                "resolution_width" => out.push_str(&width.to_string()),
                "resolution_height" => out.push_str(&height.to_string()),
                "library_directory" => out.push_str(&shared.join("libraries").to_string_lossy()),
                "classpath" => out.push_str(&cp),
                "classpath_separator" => out.push(';'),
                "path" => out.push_str(
                    &assets
                        .join("log_configs")
                        .join(segment(text(&base["logging"]["client"]["file"], "id")?)?)
                        .to_string_lossy(),
                ),
                _ => bail!("Неизвестная переменная в аргументах игры ({key})"),
            }
            rest = tail;
        }
        out.push_str(rest);
        Ok(out)
    };
    let mut argv = expand(&base["arguments"]["jvm"], window, &replace)?;
    let old_jvm = argv.is_empty();
    if old_jvm {
        argv.extend(["-XX:HeapDumpPath=MojangTricksIntelDriversForPerformance_javaw.exe_minecraft.exe.heapdump","-Dos.name=Windows 10","-Dos.version=10.0"].map(str::to_owned));
    }
    argv.extend(expand(&child["arguments"]["jvm"], window, &replace)?);
    argv.extend(extra);
    if old_jvm {
        argv.extend([
            format!("-Djava.library.path={}", library_path(req, profile)?),
            "-cp".into(),
            cp.clone(),
        ]);
    }
    argv.push(format!("-Xmx{}m", req.heap_gb * 1024));
    argv.push(format!("-Xms{}m", xms(req.heap_gb)));
    if let Some(arg) = base["logging"]["client"]["argument"].as_str() {
        argv.push(replace(arg)?);
    }
    argv.push(main.to_owned());
    let mut game = expand(&base["arguments"]["game"], window, &replace)?;
    let loader = expand(&child["arguments"]["game"], window, &replace)?;
    if let Some(old) = child["minecraftArguments"].as_str().or_else(|| {
        (loader.is_empty() && game.is_empty())
            .then(|| base["minecraftArguments"].as_str())
            .flatten()
    }) {
        game = old.split_whitespace().map(replace).collect::<Result<_>>()?;
    }
    if window && !game.iter().chain(&loader).any(|x| x == "--width") {
        game.extend([
            "--width".to_owned(),
            width.to_string(),
            "--height".to_owned(),
            height.to_string(),
        ]);
    }
    argv.extend(game);
    argv.extend(loader);
    Ok(argv)
}
fn windows_len(arg: &str) -> usize {
    let mut len = arg.encode_utf16().count();
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return len;
    }
    len += 2;
    let mut slash = 0;
    for c in arg.chars() {
        if c == '\\' {
            slash += 1;
        } else {
            if c == '"' {
                len += slash + 1;
            }
            slash = 0;
        }
    }
    len + slash
}
fn acp(s: &str) -> Result<Vec<u8>> {
    // SAFETY: GetACP has no preconditions. All buffers below are sized in the units required by Win32.
    let codepage = unsafe { GetACP() };
    if codepage == 65001 {
        return Ok(s.as_bytes().to_vec());
    }
    let wide: Vec<_> = s.encode_utf16().collect();
    let mut buf = vec![0; wide.len() * 4 + 8];
    let mut used = 0;
    // SAFETY: input and output are separate, valid for their stated lengths. Win32 reports substitution.
    let len = unsafe {
        WideCharToMultiByte(
            codepage,
            0x400,
            wide.as_ptr(),
            i32::try_from(wide.len())?,
            buf.as_mut_ptr(),
            i32::try_from(buf.len())?,
            std::ptr::null(),
            &mut used,
        )
    };
    ensure!(
        len > 0 && used == 0,
        "Длинная команда Java содержит символы вне системной кодировки Windows"
    );
    buf.truncate(len as usize);
    ensure!(
        buf.iter().filter(|c| **c == b'\\').count() == s.matches('\\').count(),
        "Системная кодировка Windows меняет параметры Java"
    );
    Ok(buf)
}
pub(super) fn arg_file(
    launcher: &Path,
    exe: &Path,
    args: &mut Vec<String>,
    major: u32,
    main: &str,
    force: bool,
) -> Result<Option<OwnedPath>> {
    let length = |a: &[String]| {
        exe.to_string_lossy().encode_utf16().count()
            + 3
            + a.iter().map(|s| windows_len(s) + 1).sum::<usize>()
    };
    if !force && length(args) <= 32767 {
        return Ok(None);
    }
    ensure!(
        major >= 9,
        "Команда запуска Java 8 слишком длинная для Windows. Переместите лаунчер в папку с более коротким путём."
    );
    let n = args
        .iter()
        .position(|s| s == main)
        .context("Не найдена точка входа")?
        + 1;
    let end = args[..n]
        .iter()
        .position(|s| s == "--disable-@files" || s.starts_with('@'))
        .unwrap_or(n);
    let dest = safe_join(
        launcher,
        &Path::new("LaunchArguments").join(format!("java-launch-{}.args", nonce())),
    )?;
    let head = format!("@{}", dest.display());
    acp(&head)?;
    let mut short = vec![head];
    short.extend_from_slice(&args[end..]);
    ensure!(
        end > 0 && length(&short) <= 32767,
        "Команда запуска остаётся слишком длинной для Windows"
    );
    let mut payload = String::new();
    for arg in &args[..end] {
        ensure!(
            !arg.contains(['\0', '\u{1a}']),
            "Неподдерживаемая команда Java"
        );
        payload.push('"');
        for ch in arg.chars() {
            match ch {
                '\\' => payload.push_str("\\\\"),
                '"' => payload.push_str("\\\""),
                '\n' => payload.push_str("\\n"),
                '\r' => payload.push_str("\\r"),
                '\t' => payload.push_str("\\t"),
                '\u{c}' => payload.push_str("\\f"),
                c => payload.push(c),
            }
        }
        payload.push_str("\"\n");
    }
    write_atomic(&dest, &acp(&payload)?)?;
    *args = short;
    Ok(Some(OwnedPath(dest)))
}
pub(super) fn retry_command(
    original: &Command,
    launcher: &Path,
    major: u32,
    main: &str,
) -> Result<(Command, OwnedPath)> {
    use std::os::windows::process::CommandExt;
    let mut args = original
        .get_args()
        .map(|s| {
            s.to_str()
                .map(str::to_owned)
                .context("Неверная кодировка параметра Java")
        })
        .collect::<Result<Vec<_>>>()?;
    let file = arg_file(
        launcher,
        Path::new(original.get_program()),
        &mut args,
        major,
        main,
        true,
    )?
    .context("Не сформирован файл аргументов Java")?;
    let mut cmd = Command::new(original.get_program());
    cmd.args(args).creation_flags(0x08000000);
    if let Some(cwd) = original.get_current_dir() {
        cmd.current_dir(cwd);
    }
    for (key, value) in original.get_envs() {
        if let Some(v) = value {
            cmd.env(key, v);
        } else {
            cmd.env_remove(key);
        }
    }
    Ok((cmd, file))
}
pub fn command(
    ctx: &Preparation<'_>,
    c: &Components,
    profile: &Profile,
    jdk: &Path,
    hooks: &Hooks,
) -> Result<(Command, Option<OwnedPath>)> {
    let r = ctx.request;
    let temp = safe_join(
        &r.minecraft,
        &Path::new("Personal/Temp/Java").join(r.name()?),
    )?;
    let home = safe_join(&r.minecraft, Path::new("Personal/Home"))?;
    let personal = safe_join(&r.minecraft, Path::new("Personal"))?;
    let dumps = safe_join(&r.instance, Path::new("crash-heaps"))?;
    std::fs::create_dir_all(&dumps)?;
    let javaw = safe_join(jdk, Path::new("bin/javaw.exe"))?;
    let mut cmd = Command::new(&javaw);
    cmd.current_dir(&r.instance);
    java::configure(&mut cmd, &temp, &home)?;
    cmd.envs(&r.environment);
    lm_steam::configure_jvm(&mut cmd);
    let skin = if ctx.desc.loader == "legacyfabric" {
        "legacy-skin-profiles.properties"
    } else {
        "skin-profiles.properties"
    };
    let mut extra = vec![
        "-Dfile.encoding=UTF-8".into(),
        "-Djava.net.preferIPv4Stack=true".into(),
        "-Djava.net.preferIPv6Addresses=false".into(),
        format!("-Djava.io.tmpdir={}", temp.display()),
        format!("-Duser.home={}", home.display()),
        format!(
            "-Dminecraft.portable.skin.registry={}",
            personal.join(skin).display()
        ),
        format!(
            "-Dminecraft.portable.identity.registry={}",
            personal.join("identity-profiles.properties").display()
        ),
        format!("-Dminecraft.portable.identity.localPlayer={}", r.uuid),
        "-XX:+ExitOnOutOfMemoryError".into(),
        "-XX:+HeapDumpOnOutOfMemoryError".into(),
        format!("-XX:HeapDumpPath={}", dumps.display()),
        if c.major >= 9 {
            "-Xlog:gc:stdout:time,uptime".into()
        } else {
            "-verbose:gc".into()
        },
    ];
    extra.extend(heap_flags(r.heap_gb));
    extra.extend(java::compatibility(c.major));
    extra.extend(hooks.args.iter().cloned());
    extra.extend(r.extra_jvm.iter().cloned());
    let version = format!("{} {}", ctx.desc.loader_name(), ctx.desc.version);
    let native = compose(r, &ctx.shared, profile, version.trim(), extra)?;
    let pack = safe_join(&r.pack, Path::new("launcher/jvm-args.txt"))?;
    let mut overrides = Vec::new();
    if pack.exists() {
        let data = String::from_utf8(read(&pack, 1 << 20)?)?;
        let mut seen = BTreeSet::new();
        for option in data
            .trim_start_matches('\u{feff}')
            .lines()
            .map(str::trim)
            .filter(|s| s.starts_with('-'))
        {
            ensure!(
                !managed_option(option),
                "Сборка не может переопределять служебные параметры лаунчера"
            );
            if seen.insert(option) {
                overrides.push(option.to_owned());
            }
        }
    }
    if let Some((path, digest)) = &profile.openal
        && native_agent_supported(path)
    {
        let interop = c
            .files
            .get("native-interop")
            .context("Не установлен компонент OpenAL")?;
        overrides.extend([
            format!("-javaagent:{}", interop.display()),
            format!("-Dlanminecraft.native.openal={}", path.display()),
            format!("-Dlanminecraft.native.openal.sha256={digest}"),
        ]);
    }
    let mut args = merge(native, profile.main()?, overrides)?;
    let file = arg_file(
        &ctx.launcher,
        &javaw,
        &mut args,
        c.major,
        profile.main()?,
        false,
    )?;
    cmd.args(args);
    Ok((cmd, file))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn compare_argv(id: &str, base: Value, child: Value) {
        let rows: Value = serde_json::from_str(
            include_str!("../tests/fixtures/argv-558.json").trim_start_matches('\u{feff}'),
        )
        .unwrap();
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        let mut req = LaunchRequest::new(
            "minecraft",
            "pack",
            "[game]",
            "ExamplePlayer",
            "12345678-1234-4234-8234-123456789012",
            0,
            8,
        );
        req.access_token = "example-token".into();
        req.window_size = Some((1200, 800));
        let shared = Path::new("[shared]");
        let libs = crate::game::libraries(shared, &base, &child).unwrap();
        let profile = Profile {
            id: id.into(),
            base,
            child,
            classpath: libs.classpath,
            natives: shared.join("versions").join(id).join("natives"),
            virtual_assets: id.contains("1.6.4"),
            openal: None,
        };
        let raw = compose(
            &req,
            shared,
            &profile,
            "ExampleVersion",
            vec!["-Dextra=fixture".into()],
        )
        .unwrap();
        let mut args = merge(raw, profile.main().unwrap(), vec![]).unwrap();
        let i = args.iter().position(|s| s == "-cp").unwrap() + 1;
        let cp = std::mem::replace(&mut args[i], "[classpath]".into());
        let expected: Vec<String> = serde_json::from_value(row["argv"].clone()).unwrap();
        assert_eq!(args, expected, "argv {id}");
        assert_eq!(
            cp.split(';').count() as u64,
            row["classpathCount"].as_u64().unwrap(),
            "classpath size {id}"
        );
        assert_eq!(
            sha256(cp.as_bytes()),
            row["classpathSha256"],
            "classpath SHA {id}"
        );
    }
    #[test]
    fn legacy_argv_matches_558() {
        let base = serde_json::from_str(
            include_str!("../../../../Program.Tests/Fixtures/LegacyLaunch/1.6.4.json")
                .trim_start_matches('\u{feff}'),
        )
        .unwrap();
        let child = serde_json::from_str(
            include_str!("../../../../Program/Resources/legacyfabric-1.6.4-0.18.2.json")
                .trim_start_matches('\u{feff}'),
        )
        .unwrap();
        compare_argv("legacyfabric-loader-0.18.2-1.6.4", base, child);
    }
    #[test]
    #[ignore = "Requires explicit read-only reference profiles, no network access"]
    fn installed_argv_matches_558() {
        let root =
            std::path::PathBuf::from(std::env::var_os("LM_RUNTIME_REFERENCE_SHARED").unwrap());
        let read =
            |id: &str| json_file(&crate::game::profile_path(&root, id).unwrap(), 8 << 20).unwrap();
        let rows: Value = serde_json::from_str(
            include_str!("../tests/fixtures/argv-558.json").trim_start_matches('\u{feff}'),
        )
        .unwrap();
        for row in rows.as_array().unwrap() {
            let id = text(row, "id").unwrap();
            let child = read(id);
            if let Some(parent) = child["inheritsFrom"].as_str() {
                compare_argv(id, read(parent), child)
            } else {
                compare_argv(id, child, Value::Null)
            }
        }
        assert!(
            crate::cached_steam_catalog(root.parent().unwrap().parent().unwrap(), 558).is_some()
        );
    }
    #[test]
    fn windows_rejects_oversized_argv_and_java_accepts_the_retry() -> Result<()> {
        use std::os::windows::process::CommandExt;
        let exe = std::env::current_exe()?;
        let temp = OwnedPath::directory(exe.parent().unwrap(), "windows 206")?;
        let java = std::env::var_os("LM_RUNTIME_TEST_JAVA");
        let mut cmd = Command::new(java.as_deref().unwrap_or(exe.as_os_str()));
        cmd.current_dir(&temp.0).creation_flags(0x08000000);
        if java.is_none() {
            cmd.arg("--list");
        }
        for i in 0..48 {
            cmd.arg(format!("-Dlauncher.qa.{i}={}", "a".repeat(800)));
        }
        cmd.arg("-XX:-UsePerfData")
            .arg("-XshowSettings:properties")
            .arg("-version");
        let err = cmd
            .output()
            .expect_err("CreateProcessW accepted > 32767 UTF-16 units");
        assert_eq!(err.raw_os_error(), Some(206));
        if java.is_some() {
            let (mut retry, args) = retry_command(&cmd, &temp.0, 17, "-version")?;
            let output = retry.output()?;
            assert!(output.status.success());
            let properties = String::from_utf8_lossy(&output.stderr);
            assert!(
                properties.contains("launcher.qa.0 = ") && properties.contains("launcher.qa.47 = ")
            );
            let path = args.0.clone();
            drop(args);
            assert!(!path.exists());
        }
        Ok(())
    }
    #[test]
    fn retry_for_file_name_exceeded_keeps_game_tokens_outside_argfile() -> Result<()> {
        let exe = std::env::current_exe()?;
        let temp = OwnedPath::directory(exe.parent().unwrap(), "retry-206")?;
        let mut cmd = Command::new("javaw.exe");
        cmd.current_dir(&temp.0)
            .env("TMP", &temp.0)
            .env_remove("OLLAMA_HOST")
            .args([
                "-cp",
                "C:\\some folder\\lib.jar",
                "client.Main",
                "--accessToken",
                "example-token",
            ]);
        assert!(retry_command(&cmd, &temp.0, 8, "client.Main").is_err());
        let (short, file) = retry_command(&cmd, &temp.0, 17, "client.Main")?;
        let args: Vec<_> = short
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                format!("@{}", file.0.display()),
                "--accessToken".into(),
                "example-token".into()
            ]
        );
        let contents = std::fs::read_to_string(&file.0)?;
        assert!(contents.contains("client.Main") && !contents.contains("example-token"));
        assert_eq!(cmd.get_current_dir(), short.get_current_dir());
        assert!(cmd.get_envs().eq(short.get_envs()));
        Ok(())
    }
    #[test]
    fn pack_cannot_redirect_managed_hooks() {
        for key in [
            "skin.export",
            "telemetry",
            "tickets",
            "notice.directory",
            "route",
            "allowSteam",
        ] {
            assert!(managed_option(&format!("-Dlanminecraft.{key}=false")));
            assert!(managed_option(&format!("-Dlanminecraft.{key}")));
        }
        assert!(!managed_option("-Dlanminecraft.ticketsExtra=true"));
    }
    #[test]
    fn heap_matches_558() {
        for row in crate::reference()["heap"].as_array().unwrap() {
            let n = row["gb"].as_u64().unwrap() as u32;
            assert_eq!(row["xms"], xms(n));
            let flags = heap_flags(n);
            let unlock = flags
                .iter()
                .position(|flag| flag == "-XX:+UnlockExperimentalVMOptions")
                .unwrap();
            for name in ["-XX:G1NewSizePercent=", "-XX:G1MaxNewSizePercent="] {
                assert!(
                    unlock
                        < flags
                            .iter()
                            .position(|flag| flag.starts_with(name))
                            .unwrap()
                );
            }
            for (idx, key) in [(4, "minYoung"), (5, "maxYoung"), (6, "g1Region")] {
                assert!(flags[idx].contains(&format!("={}", row[key])));
            }
        }
    }
    #[test]
    fn jvm_boundaries_match_558() {
        let v = &crate::reference()["jvm"];
        let argv = merge(
            serde_json::from_value(v["base"].clone()).unwrap(),
            "example.Main",
            serde_json::from_value(v["pack"].clone()).unwrap(),
        )
        .unwrap();
        assert_eq!(v["expected"], serde_json::json!(argv));
        assert!(merge(vec!["a".into(), "a".into()], "a", vec![]).is_err());
    }
    #[test]
    fn merge_preserves_option_values_and_rejects_ambiguous_commands() {
        let args = |values: &[&str]| values.iter().map(|v| v.to_string()).collect::<Vec<_>>();
        for flag in ["-jar", "-m", "--module"] {
            let base = args(&[
                "-classpath",
                "-Dkey=cp",
                "-Dkey=original",
                flag,
                "main",
                "-Dkey=game",
            ]);
            let extra = args(&["--add-opens", "-Dkey=value", "-Dkey=earlier", "-Dkey=last"]);
            assert_eq!(
                merge(base, "main", extra).unwrap(),
                [
                    "-classpath",
                    "-Dkey=cp",
                    "--add-opens",
                    "-Dkey=value",
                    "-Dkey=last",
                    flag,
                    "main",
                    "-Dkey=game"
                ]
            );
        }
        for values in [vec!["other"], vec!["main", "main"], vec!["-cp", "main"]] {
            assert!(merge(args(&values), "main", args(&["-Dtest=true"])).is_err());
        }
        assert!(merge(args(&["main"]), "main", args(&["--module-path"])).is_err());
    }

    #[test]
    fn short_java8_and_explicit_expansion_stay_direct() -> Result<()> {
        let exe = std::env::current_exe()?;
        let scratch = OwnedPath::directory(exe.parent().unwrap(), "argfile")?;
        for flag in ["@user.args", "--disable-@files"] {
            for major in [8, 17] {
                let mut args = vec![flag.to_owned(), "main".into(), "--game".into()];
                let original = args.clone();
                assert!(arg_file(&scratch.0, &exe, &mut args, major, "main", false)?.is_none());
                assert_eq!(args, original);
                args.push("a".repeat(33000));
                assert!(arg_file(&scratch.0, &exe, &mut args, major, "main", false).is_err());
                assert_eq!(args[0], flag);
                assert!(!scratch.0.join("LaunchArguments").exists());
            }
        }
        Ok(())
    }

    #[test]
    fn quotes_windows_prefix_without_losing_arguments() {
        assert_eq!(windows_len(""), 2);
        assert_eq!(windows_len("ab"), 2);
        assert_eq!(windows_len("a b\\"), 7);
    }
}
