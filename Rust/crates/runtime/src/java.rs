//! Pinned Adoptium runtime. Install helpers have their own private profile.
use crate::{Preparation, catalog::Components, store::*};
use anyhow::{Context, Result, bail, ensure};
use lm_io::safe_join;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

pub fn compatibility(major: u32) -> Vec<String> {
    let mut flags = Vec::new();
    if major >= 24 {
        flags.extend(
            [
                "--illegal-native-access=allow",
                "--enable-native-access=ALL-UNNAMED",
                "--sun-misc-unsafe-memory-access=allow",
            ]
            .map(String::from),
        );
    }
    if major >= 25 {
        flags.push("-XX:+UseCompactObjectHeaders".to_owned());
    }
    flags
}
pub fn configure(command: &mut Command, temp: &Path, home: &Path) -> Result<()> {
    for (key, _) in std::env::vars_os().filter(|(k, _)| {
        k.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("OLLAMA_")
    }) {
        command.env_remove(key);
    }
    let roaming = safe_join(home, Path::new("AppData/Roaming"))?;
    let local = safe_join(home, Path::new("AppData/Local"))?;
    for path in [temp, &roaming, &local] {
        fs::create_dir_all(path)?;
    }
    command
        .env("TEMP", temp)
        .env("TMP", temp)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("APPDATA", roaming)
        .env("LOCALAPPDATA", local)
        .creation_flags(0x08000000);
    Ok(())
}
pub async fn run_tool(
    ctx: &Preparation<'_>,
    java: &Path,
    args: &[String],
    timeout: Duration,
    stage: &str,
) -> Result<()> {
    let base = safe_join(
        &ctx.request.minecraft,
        Path::new("Personal/Temp/RuntimeDownloads"),
    )?;
    let scratch = OwnedPath::directory(&base, "java-tool")?;
    let temp = scratch.0.join("Temp");
    let home = scratch.0.join("Home");
    let mut cmd = Command::new(java);
    configure(&mut cmd, &temp, &home)?;
    cmd.arg("-XX:ErrorFile=hs_err_pid%p.log")
        .arg(format!("-Djava.io.tmpdir={}", temp.display()))
        .arg(format!("-Duser.home={}", home.display()))
        .args(args);
    execute_tool(ctx.request, scratch, cmd, timeout, stage).await
}

async fn execute_tool(
    request: &crate::LaunchRequest,
    scratch: OwnedPath,
    mut cmd: Command,
    timeout: Duration,
    stage: &str,
) -> Result<()> {
    let output = File::create(scratch.0.join("console.txt"))?;
    cmd.current_dir(&scratch.0)
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output);
    request.check()?;
    let failure = |pid, status: &str| match lm_steam::reports::save_java_failure(
        &request.minecraft,
        &scratch.0,
        stage,
        pid,
        status,
    ) {
        Ok(tail) => anyhow::anyhow!("Ошибка Java ({status}) {tail}"),
        Err(error) => {
            anyhow::anyhow!("Ошибка Java ({status}). Не удалось сохранить диагностику: {error}")
        }
    };
    let mut child = tokio::process::Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| failure(0, &format!("запуск: {e}")))?;
    let pid = child.id().unwrap_or_default();
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|e| failure(pid, &format!("ожидание: {e}")))?
        {
            return if status.success() {
                Ok(())
            } else {
                Err(failure(pid, &status.to_string()))
            };
        }
        if start.elapsed() > timeout || request.check().is_err() {
            if let Err(e) = child.kill().await {
                let error = failure(pid, &format!("остановка: {e}"));
                // A running helper may still be using its profile.
                scratch.release();
                return Err(error);
            }
            request.check()?;
            return Err(failure(pid, "Время ожидания вспомогательной Java истекло"));
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }
}
fn free_space(parent: &Path, required: u64) -> Result<()> {
    let wide: Vec<_> = parent.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0;
    // SAFETY: wide is NUL-terminated and all optional outputs are null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(available >= required, "Недостаточно места для Java");
    Ok(())
}
fn valid_install(root: &Path, pin: &Value, marker: bool) -> Result<()> {
    if marker {
        let m = json_file(&safe_join(root, Path::new(".portable-java.json"))?, 1 << 20)?;
        ensure!(
            m["SchemaVersion"] == 1
                && m["RuntimeId"] == pin["runtimeId"]
                && m["ArchiveSha256"] == pin["archiveSha256"],
            "Неверная версия Java"
        );
    }
    for rel in [
        "bin/javaw.exe",
        "bin/java.exe",
        if pin["majorVersion"] == 8 {
            "jre/lib/rt.jar"
        } else {
            "lib/modules"
        },
    ] {
        let path = safe_join(root, Path::new(rel))?;
        ensure!(
            path.is_file() && path.metadata()?.len() > 0,
            "Не найден {}",
            path.display()
        );
    }
    let release = String::from_utf8(read(&safe_join(root, Path::new("release"))?, 1 << 20)?)?;
    let version = text(pin, "javaVersion")?;
    ensure!(
        release
            .lines()
            .any(|line| line == format!("JAVA_VERSION=\"{version}\"")),
        "Версия Java отличается от ожидаемой"
    );
    Ok(())
}
fn extract(
    archive: &Path,
    stage: &Path,
    prefix: &str,
    max_bytes: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    ensure!(zip.len() <= 65536, "Слишком много файлов JDK");
    let mut bytes = 0u64;
    for i in 0..zip.len() {
        ensure!(
            !cancel.load(std::sync::atomic::Ordering::Acquire),
            "Установка Java отменена"
        );
        let mut entry = zip.by_index(i)?;
        let name = entry.name()?;
        let relative = name
            .strip_prefix(prefix)
            .context("Неожиданный корень архива Java")?;
        ensure!(
            !entry.is_symlink() && entry.enclosed_name().is_some(),
            "Неверный путь в архиве Java"
        );
        if entry.is_dir() {
            continue;
        }
        let out = safe_join(stage, Path::new(relative))?;
        bytes = bytes
            .checked_add(entry.size())
            .context("Размер JDK превышает лимит")?;
        ensure!(bytes <= max_bytes, "Превышен размер Java");
        fs::create_dir_all(out.parent().context("Неверный путь Java")?)?;
        let mut stream = File::create_new(out)?;
        use std::io::Read;
        let expected = entry.size();
        ensure!(
            io::copy(&mut entry.by_ref().take(expected + 1), &mut stream)? == expected,
            "Неполное извлечение JDK"
        );
    }
    Ok(())
}
pub async fn ensure(ctx: &Preparation<'_>, c: &Components) -> Result<PathBuf> {
    let pin = &c.java;
    let id = segment(text(pin, "runtimeId")?)?;
    let hash = text(pin, "archiveSha256")?;
    verify_hex(hash, 64)?;
    let archive_name = segment(text(pin, "archiveFileName")?)?;
    let prefix = text(pin, "archiveRootPrefix")?;
    segment(prefix.strip_suffix('/').context("Корень Java не задан")?)?;
    let base = safe_join(&ctx.launcher, Path::new("JavaRuntimes"))?;
    let installs = safe_join(&base, Path::new("runtime/windows-x64"))?;
    fs::create_dir_all(&installs)?;
    let _lock = file_lock(&safe_join(&base, Path::new(".java-cache.lock"))?)?;
    let dest = safe_join(
        &installs,
        Path::new(segment(text(pin, "installDirectoryName")?)?),
    )?;
    if valid_install(&dest, pin, true).is_ok() {
        return Ok(dest);
    }
    let old = safe_join(&installs, Path::new(&format!("java-{}", c.major)))?;
    if !dest.exists() && valid_install(&old, pin, true).is_ok() {
        return Ok(if fs::rename(&old, &dest).is_ok() {
            dest
        } else {
            old
        });
    }
    let archive = safe_join(
        &ctx.launcher,
        &Path::new("ManagedComponents/java-runtime")
            .join(id.replace('+', "_"))
            .join(archive_name),
    )?;
    let size = pin["archiveSizeBytes"]
        .as_u64()
        .context("Не задан размер Java")?;
    ensure!(
        size > 0 && size <= 1024 << 20,
        "Неизвестный размер архива Java"
    );
    let download = !matches(&archive, Some(size), Some(hash));
    let [fetch, install] = crate::stage_labels("Java", download);
    if download {
        free_space(&installs, size)?;
        let mut errors = Vec::new();
        for value in pin["downloadUris"]
            .as_array()
            .context("Нет источников Java")?
        {
            let uri = url(value.as_str().context("Неверный источник Java")?)?;
            ensure!(
                (uri.host_str() == Some("github.com")
                    && uri.path().starts_with("/adoptium/temurin")
                    && uri.path().contains("-binaries/releases/download/"))
                    || (uri.host_str() == Some("api.adoptium.net")
                        && uri.path().starts_with("/v3/binary/version/")),
                "Неизвестный поставщик Java"
            );
            let spec = FileSpec::pinned(archive.clone(), uri.as_str(), size, hash)?;
            match spec.ensure(ctx, &fetch).await {
                Ok(()) => break,
                Err(e) => {
                    ctx.request.check()?;
                    errors.push(e.to_string())
                }
            }
        }
        ensure!(
            matches(&archive, Some(size), Some(hash)),
            "Java недоступна. {}",
            errors.join(". ")
        );
    }
    let owner = archive.with_file_name(".portable-java-archive.json");
    write_json(
        &owner,
        &json!({"SchemaVersion":1,"RuntimeId":id,"ArchiveFileName":archive_name,"ArchiveSha256":hash,"MajorVersion":c.major}),
    )?;
    let required = pin["requiredFreeSpaceBytes"]
        .as_u64()
        .context("Неизвестный размер Java")?;
    free_space(&installs, required)?;
    let stage = OwnedPath::directory(&installs, ".install")?;
    ctx.report(&install, 0, 0);
    let cancel = ctx.request.cancel.clone();
    let prefix = prefix.to_owned();
    let disk = ctx.http.limits().disk().await;
    let cpu = ctx.http.limits().cpu().await;
    let stage = tokio::task::spawn_blocking(move || -> Result<OwnedPath> {
        let (_disk, _cpu) = (disk, cpu);
        extract(&archive, &stage.0, &prefix, required.min(2 << 30), &cancel)?;
        Ok(stage)
    })
    .await??;
    valid_install(&stage.0, pin, false)?;
    if pin["verifyFlags"] == true {
        let mut flags = compatibility(c.major);
        flags.push("-version".to_owned());
        run_tool(
            ctx,
            &stage.0.join("bin/java.exe"),
            &flags,
            Duration::from_secs(20),
            "Проверка среды Java",
        )
        .await?;
    }
    write_json(
        &stage.0.join(".portable-java.json"),
        &json!({"SchemaVersion":1,"RuntimeId":id,"ArchiveSha256":hash,"JavaVersion":pin["javaVersion"],"InstalledAtUtc":chrono::Utc::now().to_rfc3339()}),
    )?;
    ctx.request.check()?;
    let backup = installs.join(format!(".repair-{}", nonce()));
    if dest.exists() {
        let marker = json_file(
            &safe_join(&dest, Path::new(".portable-java.json"))?,
            1 << 20,
        )
        .context("Нельзя заменить неизвестную установку Java")?;
        ensure!(
            marker["SchemaVersion"] == 1 && marker["RuntimeId"].is_string(),
            "Папка Java не принадлежит лаунчеру"
        );
        fs::rename(&dest, &backup)?;
    }
    for attempt in 1..=6 {
        match fs::rename(&stage.0, &dest) {
            Ok(()) => {
                if backup.exists() {
                    let _ = fs::remove_dir_all(&backup);
                }
                return Ok(dest);
            }
            Err(e) if attempt == 6 => {
                if backup.exists() {
                    fs::rename(&backup, &dest)?;
                }
                return Err(e.into());
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
        }
    }
    bail!("Ошибка установки Java")
}

#[cfg(test)]
mod failure_tests {
    use super::*;

    #[test]
    fn helper_exit() {
        if std::env::var("LM_QA_HELPER").as_deref() == Ok("exit") {
            let pid = std::process::id();
            fs::write(
                format!("hs_err_pid{pid}.log"),
                "# EXCEPTION_ACCESS_VIOLATION\n",
            )
            .unwrap();
            eprintln!("test-error password=should-not-leak");
            std::process::exit(0xc0000005u32 as i32);
        }
    }

    #[test]
    fn helper_failure_survives_scratch_cleanup() -> Result<()> {
        let exe = std::env::current_exe()?;
        let root = OwnedPath::directory(exe.parent().unwrap(), "java-qa")?;
        let request =
            crate::LaunchRequest::new(&root.0, "Packs/QA", "Personal/Instances/QA", "QA", "", 0, 2);
        let scratch = OwnedPath::directory(&root.0, "java-tool")?;
        let cwd = scratch.0.clone();
        let mut cmd = Command::new(exe);
        cmd.args(["--exact", "java::failure_tests::helper_exit", "--nocapture"])
            .env("LM_QA_HELPER", "exit");
        let err = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(execute_tool(
                &request,
                scratch,
                cmd,
                Duration::from_secs(15),
                "Проверка класса Test",
            ))
            .unwrap_err()
            .to_string();
        assert!(!cwd.exists());
        assert!(
            err.contains("0xc0000005")
                && err.contains("test-error")
                && !err.contains("should-not-leak"),
            "{err}"
        );
        let path = fs::read_dir(root.0.join("Personal/Logs/JavaTools"))?
            .next()
            .unwrap()?
            .path();
        let saved = fs::read_to_string(path)?;
        assert!(
            saved.contains("Проверка класса Test")
                && saved.contains("0xc0000005")
                && saved.contains("EXCEPTION_ACCESS_VIOLATION")
                && !saved.contains("should-not-leak")
        );
        Ok(())
    }
}
